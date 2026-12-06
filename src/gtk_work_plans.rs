//! GTK controls over the shared Eva plan work card.
use super::gtk;
use companion_host::{
    plan_work_card::{
        Action, DraftTask, Proposal, ReportRecoveryCode, ReportReleaseApproval,
        ReportRetentionView, Review, View,
    },
    ContextRef,
};
use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc};

type ActionSink = Rc<dyn Fn(u64, Action) -> Result<(), String>>;
type DraftActionSink = Rc<dyn Fn(u64, String) -> Result<(), String>>;

const ROLES: [(&str, &str); 6] = [
    ("architect", "Architect"),
    ("research", "Research"),
    ("coding", "Coding"),
    ("testing", "Testing"),
    ("review", "Review"),
    ("optimization", "Optimization"),
];

fn preparation_allowed(
    supported: bool,
    pending: bool,
    binding_prepared: Option<bool>,
    selected_ready: bool,
) -> bool {
    supported && !pending && binding_prepared != Some(false) && selected_ready
}

fn append_reviewed_tasks(
    authored: &[DraftTask],
    proposed: &[DraftTask],
) -> Result<Vec<DraftTask>, &'static str> {
    if proposed.is_empty() || authored.len() + proposed.len() > 32 {
        return Err("Keep the combined draft within 32 tasks.");
    }
    let combined = authored.iter().chain(proposed).cloned().collect::<Vec<_>>();
    let mut ids = std::collections::BTreeSet::new();
    if combined.iter().any(|task| !ids.insert(task.id.as_str())) {
        return Err("Task IDs must be unique across authored and proposed rows.");
    }
    let encoded = serde_json::to_vec(&serde_json::json!({"schema_version":1,"tasks":&combined}))
        .map_err(|_| "The combined draft cannot be encoded.")?;
    if encoded.len() > 16 * 1024 {
        return Err("Keep the combined plan within 16 KiB.");
    }
    Ok(combined)
}

#[derive(Clone)]
pub(super) struct PlanPane(Rc<Controls>);

struct Controls {
    root: gtk::Expander,
    refresh: gtk::Button,
    list: Picker,
    review: gtk::Button,
    status: gtk::Label,
    graph: gtk::Label,
    repair_actions: gtk::Box,
    repair_buttons: RefCell<Vec<gtk::Button>>,
    repair_signature: RefCell<String>,
    target: Picker,
    suggestion: Picker,
    suggestion_text: gtk::Label,
    bind: gtk::Button,
    prepare: gtk::Button,
    bound: gtk::Label,
    approve: gtk::Button,
    confirm_retirement: gtk::CheckButton,
    retire: gtk::Button,
    seal_report: gtk::Button,
    preview_retention: gtk::Button,
    retention_digest: gtk::Label,
    confirm_retention: gtk::CheckButton,
    retire_retaining: gtk::Button,
    retention_key: RefCell<Option<(String, String, String)>>,
    reports: gtk::Expander,
    load_reports: gtk::Button,
    report_list: Picker,
    read_report: gtk::Button,
    report_procedure: gtk::Button,
    preview_release: gtk::Button,
    release_digest: gtk::Label,
    confirm_release: gtk::CheckButton,
    release_report: gtk::Button,
    release_key: RefCell<Option<(String, String, String)>>,
    report_recovery: gtk::Expander,
    report_recovery_export: gtk::Button,
    report_recovery_cancel: gtk::Button,
    report_recovery_offer: gtk::Entry,
    report_recovery_code: gtk::Entry,
    report_recovery_claim: gtk::Button,
    recovery: gtk::Expander,
    recovery_export: gtk::Button,
    recovery_cancel: gtk::Button,
    recovery_offer: gtk::Entry,
    recovery_code: gtk::Entry,
    recovery_claim: gtk::Button,
    report_status: gtk::Label,
    report_title: gtk::Label,
    report_scroll: gtk::ScrolledWindow,
    report_text: gtk::TextView,
    transfer_address: gtk::Entry,
    transfer_destination: gtk::Entry,
    transfer_export: gtk::Button,
    transfer_offer: gtk::Entry,
    transfer_code: gtk::Entry,
    transfer_claim: gtk::Button,
    task_id: gtk::Entry,
    role: Picker,
    goal: gtk::Entry,
    dependencies: gtk::Entry,
    add: gtk::Button,
    remove: gtk::Button,
    save: gtk::Button,
    draft_summary: gtk::Label,
    draft: RefCell<Vec<DraftTask>>,
    scope: RefCell<Option<ContextRef>>,
    view: RefCell<Option<View>>,
    signature: RefCell<String>,
    saved_plan: RefCell<Option<String>>,
    preferred_plan: RefCell<Option<String>>,
    binding_choices: RefCell<String>,
    report_choices: RefCell<String>,
    action: ActionSink,
    model_goal: gtk::Entry,
    model_request: gtk::Button,
    model_load: gtk::Button,
    model_status: gtk::Label,
    model_error: RefCell<Option<String>>,
    model_tasks: gtk::Label,
    model_view: RefCell<Option<companion_host::plan_draft::PlanDraftView>>,
    model_scope: RefCell<Option<ContextRef>>,
    model_busy: std::cell::Cell<bool>,
    model_loaded: std::cell::Cell<bool>,
    model_action: RefCell<Option<DraftActionSink>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_host::plan_work_card::{
        PlanRecoveryCode, PlanRecoveryView, ReportRetentionApproval, RetainedReportView,
        RetainedReportsView,
    };
    use companion_host::{
        PlanCatalogEntry, PreparedGoalCheck, PreparedGoalVerdict, RetainedPlanReportEntry,
    };
    use std::{cell::Cell, sync::Arc};

    fn view(reports: Option<RetainedReportsView>) -> View {
        View {
            project_id: "project".into(),
            rows: Vec::new(),
            loaded: true,
            pending: false,
            preparation_supported: false,
            repair_supported: false,
            status: String::new(),
            saved_plan: None,
            review: None,
            proposals: Vec::new(),
            binding: None,
            receiver_address: String::new(),
            transfer: None,
            retained_reports: reports,
            report_retention: None,
            plan_recovery: None,
        }
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn eva_draft_requires_explicit_request_load_and_separate_save() {
        gtk::init().expect("GTK display");
        let parent = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let sink = actions.clone();
        let pane = PlanPane::attach(
            &parent,
            Rc::new(move |revision, action| {
                sink.borrow_mut().push((revision, action));
                Ok(())
            }),
        );
        let requests = Rc::new(RefCell::new(Vec::new()));
        let sink = requests.clone();
        pane.set_draft_action(Rc::new(move |revision, goal| {
            sink.borrow_mut().push((revision, goal));
            Ok(())
        }));
        let scope = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 4,
        };
        pane.render(Some(&scope), Some(view(None)));
        pane.render_model(Some(&scope), None, false);
        let c = &pane.0;
        c.model_goal.set_text("Inspect the build");
        assert!(requests.borrow().is_empty());
        c.model_request.emit_clicked();
        assert_eq!(&*requests.borrow(), &[(4, "Inspect the build".to_owned())]);
        pane.set_draft_action(Rc::new(|_, _| {
            Err("Stop using selected material first.".into())
        }));
        c.model_request.emit_clicked();
        assert_eq!(
            c.model_status.text().as_str(),
            "Stop using selected material first."
        );
        pane.render_model(Some(&scope), None, false);
        assert_eq!(
            c.model_status.text().as_str(),
            "Stop using selected material first."
        );
        c.model_goal
            .set_text("Edited goal clears the previous error");
        let model = companion_host::plan_draft::PlanDraftView {
            pending: false,
            status: "Ready for review",
            tasks: vec![DraftTask {
                id: "inspect".into(),
                role: "testing".into(),
                description: "<untrusted> intended check".into(),
                dependencies: vec![],
            }],
        };
        pane.render_model(Some(&scope), Some(model.clone()), false);
        assert!(c.draft.borrow().is_empty());
        assert!(actions.borrow().is_empty());
        assert!(c.model_tasks.text().contains("<untrusted>"));
        c.draft.borrow_mut().push(DraftTask {
            id: "manual".into(),
            role: "research".into(),
            description: "Authored task".into(),
            dependencies: vec![],
        });
        c.goal.set_text("Unfinished independent author input");
        c.model_load.emit_clicked();
        assert_eq!(c.draft.borrow().len(), 2);
        assert_eq!(
            c.goal.text().as_str(),
            "Unfinished independent author input"
        );
        c.goal.set_text("");
        assert!(actions.borrow().is_empty());
        c.save.emit_clicked();
        assert!(
            matches!(&actions.borrow()[0], (4, Action::Create { tasks }) if tasks.len() == 2 && tasks[0].id == "manual" && tasks[1].id == "inspect")
        );
        let revised = ContextRef {
            revision: 5,
            ..scope
        };
        pane.render(Some(&revised), Some(view(None)));
        pane.render_model(Some(&revised), None, true);
        assert_eq!(c.draft.borrow().len(), 2);
        assert!(c.model_goal.text().is_empty());
        c.model_goal.set_text("Do not submit while busy");
        c.model_request.emit_clicked();
        assert_eq!(requests.borrow().len(), 1);
    }

    #[test]
    fn reviewed_append_is_atomic_on_duplicates_count_and_serialized_budget() {
        let task = |id: &str| DraftTask {
            id: id.into(),
            role: "testing".into(),
            description: "Intended check".into(),
            dependencies: vec![],
        };
        let authored = vec![task("manual")];
        assert!(append_reviewed_tasks(&authored, &[task("manual")]).is_err());
        assert_eq!(authored[0].id, "manual");
        let many = (0..32).map(|n| task(&format!("t-{n}"))).collect::<Vec<_>>();
        assert!(append_reviewed_tasks(&many, &[task("new")]).is_err());
        let mut huge = task("huge");
        huge.description = "界".repeat(5500);
        assert!(append_reviewed_tasks(&authored, &[huge]).is_err());
        let appended = append_reviewed_tasks(&authored, &[task("proposed")]).unwrap();
        assert_eq!(
            appended.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["manual", "proposed"]
        );
    }

    #[test]
    fn preparation_gate_preserves_legacy_binding_and_allows_only_prepared_replacement() {
        assert!(preparation_allowed(true, false, None, true));
        assert!(preparation_allowed(true, false, Some(true), true));
        assert!(!preparation_allowed(true, false, Some(false), true));
        assert!(!preparation_allowed(false, false, Some(true), true));
        assert!(!preparation_allowed(true, true, Some(true), true));
        assert!(!preparation_allowed(true, false, None, false));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn ready_node_preparation_needs_no_suggestion_and_never_approves_automatically() {
        gtk::init().expect("GTK display");
        let parent = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let observed = actions.clone();
        let pane = PlanPane::attach(
            &parent,
            Rc::new(move |revision, action| {
                observed.borrow_mut().push((revision, action));
                Ok(())
            }),
        );
        let scope = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        };
        let mut current = view(None);
        current.preparation_supported = true;
        current.rows = vec![PlanCatalogEntry {
            plan_id: "plan".into(),
            label: "Plan".into(),
            state: "ready".into(),
            origin: scope.clone(),
            control: None,
            node_count: 2,
            counts: None,
            retirable: false,
            detail: None,
        }];
        current.review = Some(Review {
            plan_id: "plan".into(),
            repair_failures: None,
            prepared_goal_checks: Vec::new(),
            graph: serde_json::json!({"tasks":[]}),
            nodes: vec![
                companion_host::PlanNodeView {
                    node_id: "ready".into(),
                    state: "ready".into(),
                    operation_id: None,
                    proof: None,
                },
                companion_host::PlanNodeView {
                    node_id: "blocked".into(),
                    state: "blocked".into(),
                    operation_id: None,
                    proof: None,
                },
            ],
            retirement_digest: None,
        });
        pane.render(Some(&scope), Some(current.clone()));
        let c = &pane.0;
        select(&c.list, "plan");
        select(&c.target, "ready");
        c.update_buttons();
        assert!(c.prepare.is_visible());
        assert!(c.prepare.is_sensitive());
        assert!(c.target.widget.is_visible());
        assert!(!c.bind.is_sensitive());
        assert!(!c.approve.is_sensitive());
        assert!(actions.borrow().is_empty());
        c.prepare.emit_clicked();
        assert!(
            matches!(&actions.borrow()[0],(7,Action::PrepareNode{plan_id,node_id}) if plan_id=="plan" && node_id=="ready")
        );
        // Goal evidence is a separate reviewed fact: no verdict may change
        // this blocked node, emit another action, or approve the task.
        {
            let reviewed = current.review.as_mut().unwrap();
            reviewed.nodes[1].operation_id = Some("operation-goal".into());
            reviewed.nodes[1].proof = Some(companion_host::PlanOperationProof {
                origin: scope.clone(),
                task_id: Some("task-goal".into()),
                owner_state: "unknown".into(),
                report_revision: 1,
                receipt: None,
            });
        }
        let labels = [
            "Saved goal check pending",
            "Saved goal matches",
            "Saved goal differs",
        ];
        for (verdict, label) in [
            (PreparedGoalVerdict::Awaiting, labels[0]),
            (PreparedGoalVerdict::Matched, labels[1]),
            (PreparedGoalVerdict::Mismatch, labels[2]),
        ] {
            current.review.as_mut().unwrap().prepared_goal_checks = vec![PreparedGoalCheck {
                node_id: "blocked".into(),
                operation_id: "operation-goal".into(),
                verdict,
            }];
            pane.render(Some(&scope), Some(current.clone()));
            let text = c.graph.text();
            assert!(text.contains("blocked · blocked") && text.contains(label));
            assert!(labels
                .iter()
                .filter(|other| **other != label)
                .all(|other| !text.contains(*other)));
            assert_eq!(current.review.as_ref().unwrap().nodes[1].state, "blocked");
            assert_eq!(actions.borrow().len(), 1);
            assert!(!c.approve.is_sensitive());
        }
        current
            .review
            .as_mut()
            .unwrap()
            .prepared_goal_checks
            .clear();
        pane.render(Some(&scope), Some(current.clone()));
        assert!(labels.iter().all(|label| !c.graph.text().contains(*label)));
        current.review.as_mut().unwrap().prepared_goal_checks = vec![PreparedGoalCheck {
            node_id: "blocked".into(),
            operation_id: "other-operation".into(),
            verdict: PreparedGoalVerdict::Mismatch,
        }];
        pane.render(Some(&scope), Some(current.clone()));
        assert!(labels.iter().all(|label| !c.graph.text().contains(*label)));
        assert_eq!(actions.borrow().len(), 1);
        current
            .review
            .as_mut()
            .unwrap()
            .prepared_goal_checks
            .clear();
        current.pending = true;
        pane.render(Some(&scope), Some(current.clone()));
        c.prepare.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        current.pending = false;
        current.preparation_supported = false;
        pane.render(Some(&scope), Some(current.clone()));
        c.prepare.emit_clicked();
        assert!(!c.prepare.is_visible());
        assert_eq!(actions.borrow().len(), 1);
        current.preparation_supported = true;
        current.review.as_mut().unwrap().nodes[0].state = "in_flight".into();
        pane.render(Some(&scope), Some(current));
        c.prepare.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        pane.render(None, None);
        c.prepare.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn repair_buttons_require_exact_review_scope_and_explicit_user_action() {
        gtk::init().expect("GTK display");
        let parent = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let observed = actions.clone();
        let pane = PlanPane::attach(
            &parent,
            Rc::new(move |revision, action| {
                observed.borrow_mut().push((revision, action));
                Ok(())
            }),
        );
        let scope = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        };
        let node = companion_host::PlanNodeView {
            node_id: "verify".into(),
            operation_id: Some("operation".into()),
            state: "failed".into(),
            proof: Some(companion_host::PlanOperationProof {
                origin: scope.clone(),
                task_id: Some("task".into()),
                owner_state: "failed".into(),
                report_revision: 3,
                receipt: Some(companion_host::PlanReceiptView {
                    executor: "host".into(),
                    reference: "task".into(),
                    verified: false,
                }),
            }),
        };
        let mut current = view(None);
        current.repair_supported = true;
        current.rows = vec![PlanCatalogEntry {
            plan_id: "plan".into(),
            label: "Plan".into(),
            origin: scope.clone(),
            control: None,
            node_count: 1,
            state: "failed".into(),
            counts: None,
            retirable: false,
            detail: None,
        }];
        current.review = Some(Review {
            plan_id: "plan".into(),
            graph: serde_json::json!({"tasks":[{"id":"verify","role":"testing","description":"Untrusted intended verification","dependencies":[]}]}),
            nodes: vec![node],
            repair_failures: None,
            prepared_goal_checks: vec![],
            retirement_digest: None,
        });
        pane.render(Some(&scope), Some(current.clone()));
        let c = &pane.0;
        select(&c.list, "plan");
        assert_eq!(
            c.repair_buttons.borrow().len(),
            1,
            "legacy offer remains available"
        );
        current.review.as_mut().unwrap().repair_failures = Some(vec![]);
        pane.render(Some(&scope), Some(current.clone()));
        assert!(
            c.repair_buttons.borrow().is_empty(),
            "negotiated empty evidence hides the offer"
        );
        current.review.as_mut().unwrap().repair_failures =
            Some(vec![companion_host::PlanRepairFailure {
                node_id: "verify".into(),
                operation_id: "operation".into(),
                repair_digest: "a".repeat(64),
                validation_attempt: 1,
                exit_code: 7,
            }]);
        pane.render(Some(&scope), Some(current.clone()));
        assert_eq!(c.repair_buttons.borrow().len(), 1);
        let line = c.repair_actions.first_child().unwrap();
        let attempt = line
            .first_child()
            .unwrap()
            .next_sibling()
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(
            attempt.text().as_str(),
            "Validation attempt 1 failed (exit 7)"
        );
        assert!(actions.borrow().is_empty());
        assert!(!c.approve.is_sensitive());
        let old = c.repair_buttons.borrow()[0].clone();
        assert_eq!(old.label().unwrap().as_str(), "Prepare repair proposal");
        old.emit_clicked();
        assert!(
            matches!(&actions.borrow()[0],(7,Action::ProposeRepair{plan_id,node_id}) if plan_id=="plan" && node_id=="verify")
        );
        current.pending = true;
        pane.render(Some(&scope), Some(current.clone()));
        assert!(!old.is_sensitive());
        old.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        current.pending = false;
        let failure = &mut current
            .review
            .as_mut()
            .unwrap()
            .repair_failures
            .as_mut()
            .unwrap()[0];
        failure.validation_attempt = 2;
        failure.repair_digest = "b".repeat(64);
        // Node state and proof remain identical; only authoritative failed attempt changes.
        pane.render(Some(&scope), Some(current.clone()));
        old.emit_clicked();
        assert_eq!(
            actions.borrow().len(),
            1,
            "detached old attempt cannot request the newer same-state repair"
        );
        let line = c.repair_actions.first_child().unwrap();
        let attempt = line
            .first_child()
            .unwrap()
            .next_sibling()
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(
            attempt.text().as_str(),
            "Validation attempt 2 failed (exit 7)"
        );
        let fresh = c.repair_buttons.borrow()[0].clone();
        fresh.emit_clicked();
        assert_eq!(actions.borrow().len(), 2);
        current.repair_supported = false;
        pane.render(Some(&scope), Some(current.clone()));
        fresh.emit_clicked();
        assert_eq!(actions.borrow().len(), 2);
        assert!(c.repair_buttons.borrow().is_empty());
        current.repair_supported = true;
        current.review.as_mut().unwrap().nodes[0].state = "completed".into();
        pane.render(Some(&scope), Some(current.clone()));
        assert!(c.repair_buttons.borrow().is_empty());
        let revised = ContextRef {
            revision: 8,
            ..scope
        };
        pane.render(Some(&revised), None);
        fresh.emit_clicked();
        assert_eq!(actions.borrow().len(), 2);
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn report_procedure_is_explicit_and_matches_open_report_and_selected_grant() {
        gtk::init().expect("GTK display");
        let parent = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let observed = actions.clone();
        let pane = PlanPane::attach(
            &parent,
            Rc::new(move |rev, action| {
                observed.borrow_mut().push((rev, action));
                Ok(())
            }),
        );
        let scope = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        };
        let digest = "a".repeat(64);
        let mut model = view(Some(RetainedReportsView {
            loaded: true,
            rows: vec![RetainedPlanReportEntry {
                plan_id: "report".into(),
                report_digest: digest.clone(),
                available: true,
                label: Some("Report".into()),
            }],
            report: Some(RetainedReportView {
                plan_id: "report".into(),
                procedure_digest: Some(digest.clone()),
                text: Arc::from("Verified retained report"),
            }),
            ..Default::default()
        }));
        pane.render(Some(&scope), Some(model.clone()));
        let c = &pane.0;
        select(&c.report_list, "report");
        assert!(actions.borrow().is_empty());
        assert!(c.report_procedure.is_sensitive());
        c.report_procedure.emit_clicked();
        assert!(
            matches!(&actions.borrow()[0],(7,Action::ReviewReportProcedure {plan_id,report_digest}) if plan_id=="report" && report_digest==&digest)
        );
        model.pending = true;
        pane.render(Some(&scope), Some(model.clone()));
        c.report_procedure.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        model.pending = false;
        model.retained_reports.as_mut().unwrap().rows[0].report_digest = "b".repeat(64);
        pane.render(Some(&scope), Some(model.clone()));
        c.report_procedure.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        model.retained_reports.as_mut().unwrap().rows[0].report_digest = digest;
        model
            .retained_reports
            .as_mut()
            .unwrap()
            .report
            .as_mut()
            .unwrap()
            .procedure_digest = None;
        pane.render(Some(&scope), Some(model));
        c.report_procedure.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        assert!(!c.report_procedure.is_visible());
        pane.render(None, None);
        c.report_procedure.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
    }

    fn contents(controls: &Controls) -> String {
        let buffer = controls.report_text.buffer();
        let (start, end) = buffer.bounds();
        buffer.text(&start, &end, true).to_string()
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn retained_reports_require_explicit_native_actions_and_clear_at_scope_boundaries() {
        gtk::init().expect("GTK display");
        let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let window = gtk::Window::builder()
            .child(&body)
            .default_width(360)
            .build();
        let actions = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&actions);
        let pane = PlanPane::attach(
            &body,
            Rc::new(move |revision, action| {
                observed.borrow_mut().push((revision, action));
                Ok(())
            }),
        );
        let controls = &pane.0;
        let scope = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 7,
        };
        pane.render(
            Some(&scope),
            Some(view(Some(RetainedReportsView::default()))),
        );
        controls.root.set_expanded(true);
        controls.reports.set_expanded(true);
        window.present();
        while gtk::glib::MainContext::default().iteration(false) {}
        assert!(
            actions.borrow().is_empty(),
            "showing reports must not fetch them"
        );
        controls.load_reports.emit_clicked();
        assert!(matches!(&actions.borrow()[0], (7, Action::ListReports)));

        let mut model = view(Some(RetainedReportsView {
            loaded: true,
            rows: vec![
                RetainedPlanReportEntry {
                    plan_id: "plan-available".into(),
                    label: Some("Completed build".into()),
                    report_digest: "a".repeat(64),
                    available: true,
                },
                RetainedPlanReportEntry {
                    plan_id: "plan-unavailable".into(),
                    label: None,
                    report_digest: "b".repeat(64),
                    available: false,
                },
            ],
            report: None,
            status: String::new(),
            release_supported: true,
            release_approval: None,
            ..Default::default()
        }));
        pane.render(Some(&scope), Some(model.clone()));
        select(&controls.report_list, "plan-unavailable");
        assert!(!controls.read_report.is_sensitive());
        controls.read_report.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        select(&controls.report_list, "plan-available");
        assert!(controls.read_report.is_sensitive());
        model.pending = true;
        pane.render(Some(&scope), Some(model.clone()));
        assert!(!controls.load_reports.is_sensitive());
        assert!(!controls.read_report.is_sensitive());
        controls.load_reports.emit_clicked();
        controls.read_report.emit_clicked();
        assert_eq!(actions.borrow().len(), 1);
        model.pending = false;
        pane.render(Some(&scope), Some(model.clone()));
        controls.read_report.emit_clicked();
        assert!(
            matches!(&actions.borrow()[1], (7, Action::ReadReport { plan_id }) if plan_id == "plan-available")
        );

        let exact = "{\n  \"text\": \"<b>literal</b> 雪\"\n}";
        model.retained_reports.as_mut().unwrap().report = Some(RetainedReportView {
            procedure_digest: None,
            plan_id: "plan-available".into(),
            text: Arc::from(exact),
        });
        pane.render(Some(&scope), Some(model.clone()));
        assert_eq!(contents(controls), exact);
        assert!(!controls.report_text.is_editable());
        assert_eq!(controls.report_scroll.max_content_height(), 320);
        let rewrites = Rc::new(Cell::new(0));
        let changed = Rc::clone(&rewrites);
        controls
            .report_text
            .buffer()
            .connect_changed(move |_| changed.set(changed.get() + 1));
        pane.render(Some(&scope), Some(model.clone()));
        model.pending = true;
        pane.render(Some(&scope), Some(model.clone()));
        assert_eq!(
            rewrites.get(),
            0,
            "unchanged report text must retain its GTK buffer"
        );
        assert_eq!(actions.borrow().len(), 2);

        let mut withdrawn = model.clone();
        withdrawn.retained_reports = None;
        pane.render(Some(&scope), Some(withdrawn));
        assert!(!controls.reports.is_visible());
        assert!(contents(controls).is_empty());
        assert_eq!(&*controls.report_list.ids.borrow(), &[String::new()]);

        model.pending = false;
        pane.render(Some(&scope), Some(model));
        assert_eq!(contents(controls), exact);
        let revised = ContextRef {
            revision: 8,
            ..scope
        };
        pane.render(
            Some(&revised),
            Some(view(Some(RetainedReportsView::default()))),
        );
        assert!(contents(controls).is_empty());
        assert_eq!(&*controls.report_list.ids.borrow(), &[String::new()]);
        assert!(!controls.reports.is_expanded());
        pane.render(None, None);
        assert!(contents(controls).is_empty());
        assert!(!controls.root.is_visible());
        assert_eq!(actions.borrow().len(), 2);

        let mut active = view(Some(RetainedReportsView::default()));
        active.rows.push(PlanCatalogEntry {
            plan_id: "plan-available".into(),
            label: "Completed build".into(),
            origin: revised.clone(),
            control: None,
            node_count: 0,
            state: "completed".into(),
            counts: None,
            retirable: true,
            detail: None,
        });
        active.review = Some(Review {
            plan_id: "plan-available".into(),
            repair_failures: None,
            prepared_goal_checks: Vec::new(),
            graph: serde_json::json!({"tasks": []}),
            nodes: Vec::new(),
            retirement_digest: Some("c".repeat(64)),
        });
        active.report_retention = Some(ReportRetentionView {
            plan_id: "plan-available".into(),
            can_seal: true,
            can_preview: false,
            approval: None,
        });
        pane.render(Some(&revised), Some(active.clone()));
        select(&controls.list, "plan-available");
        assert_eq!(actions.borrow().len(), 2);
        controls.seal_report.emit_clicked();
        assert!(
            matches!(&actions.borrow()[2], (8, Action::SealReport { plan_id }) if plan_id == "plan-available")
        );
        active.report_retention.as_mut().unwrap().can_seal = false;
        active.report_retention.as_mut().unwrap().can_preview = true;
        pane.render(Some(&revised), Some(active.clone()));
        controls.seal_report.emit_clicked();
        assert_eq!(actions.borrow().len(), 3);
        controls.preview_retention.emit_clicked();
        assert!(
            matches!(&actions.borrow()[3], (8, Action::PreviewReportRetention { plan_id }) if plan_id == "plan-available")
        );
        active.report_retention.as_mut().unwrap().approval = Some(ReportRetentionApproval {
            report_digest: "d".repeat(64),
            retention_digest: "e".repeat(64),
        });
        pane.render(Some(&revised), Some(active.clone()));
        assert!(controls.retention_digest.text().contains(&"d".repeat(64)));
        assert!(
            controls
                .retention_digest
                .measure(gtk::Orientation::Horizontal, -1)
                .0
                < 280
        );
        assert!(!controls.confirm_retention.is_active());
        controls.retire_retaining.emit_clicked();
        assert_eq!(actions.borrow().len(), 4);
        controls.confirm_retention.set_active(true);
        active
            .report_retention
            .as_mut()
            .unwrap()
            .approval
            .as_mut()
            .unwrap()
            .retention_digest = "f".repeat(64);
        pane.render(Some(&revised), Some(active.clone()));
        assert!(
            !controls.confirm_retention.is_active(),
            "changed approval needs fresh consent"
        );
        controls.retire_retaining.emit_clicked();
        assert_eq!(actions.borrow().len(), 4);
        controls.confirm_retention.set_active(true);
        controls.retire_retaining.emit_clicked();
        assert!(
            matches!(&actions.borrow()[4], (8, Action::RetireRetainingReport { plan_id, retention_digest })
            if plan_id == "plan-available" && retention_digest == &"f".repeat(64))
        );
        assert!(!controls.confirm_retention.is_active());
        active.pending = true;
        pane.render(Some(&revised), Some(active.clone()));
        controls.preview_retention.emit_clicked();
        controls.confirm_retention.set_active(true);
        controls.retire_retaining.emit_clicked();
        assert_eq!(actions.borrow().len(), 5);
        active.pending = false;
        active.report_retention = None;
        pane.render(Some(&revised), Some(active));
        assert!(controls.retention_digest.text().is_empty());
        assert!(!controls.confirm_retention.is_active());
        controls.seal_report.emit_clicked();
        controls.preview_retention.emit_clicked();
        controls.retire_retaining.emit_clicked();
        assert_eq!(actions.borrow().len(), 5);
        let mut release = view(Some(RetainedReportsView {
            loaded: true,
            rows: vec![RetainedPlanReportEntry {
                plan_id: "plan-unavailable".into(),
                label: None,
                report_digest: "b".repeat(64),
                available: false,
            }],
            report: None,
            status: String::new(),
            release_supported: true,
            release_approval: None,
            ..Default::default()
        }));
        pane.render(Some(&revised), Some(release.clone()));
        select(&controls.report_list, "plan-unavailable");
        assert!(!controls.read_report.is_sensitive());
        assert!(controls.preview_release.is_sensitive());
        assert_eq!(actions.borrow().len(), 5);
        controls.preview_release.emit_clicked();
        assert!(
            matches!(&actions.borrow()[5], (8, Action::PreviewReportRelease { plan_id }) if plan_id == "plan-unavailable")
        );
        release.retained_reports.as_mut().unwrap().release_approval = Some(ReportReleaseApproval {
            plan_id: "plan-unavailable".into(),
            report_digest: "b".repeat(64),
            release_digest: "c".repeat(64),
        });
        pane.render(Some(&revised), Some(release.clone()));
        assert!(controls.release_digest.text().contains(&"b".repeat(64)));
        assert!(!controls.confirm_release.is_active());
        controls.release_report.emit_clicked();
        assert_eq!(actions.borrow().len(), 6);
        controls.confirm_release.set_active(true);
        release
            .retained_reports
            .as_mut()
            .unwrap()
            .release_approval
            .as_mut()
            .unwrap()
            .release_digest = "d".repeat(64);
        pane.render(Some(&revised), Some(release.clone()));
        assert!(!controls.confirm_release.is_active());
        controls.release_report.emit_clicked();
        assert_eq!(actions.borrow().len(), 6);
        controls.confirm_release.set_active(true);
        controls.release_report.emit_clicked();
        assert!(
            matches!(&actions.borrow()[6], (8, Action::ReleaseReport { plan_id, release_digest })
            if plan_id == "plan-unavailable" && release_digest == &"d".repeat(64))
        );
        controls.confirm_release.set_active(true);
        controls.report_list.widget.set_selected(0);
        assert!(!controls.confirm_release.is_active());
        select(&controls.report_list, "plan-unavailable");
        controls.confirm_release.set_active(true);
        release.retained_reports.as_mut().unwrap().release_supported = false;
        pane.render(Some(&revised), Some(release));
        assert!(!controls.confirm_release.is_active());
        assert!(controls.release_digest.text().is_empty());
        controls.preview_release.emit_clicked();
        controls.release_report.emit_clicked();
        assert_eq!(actions.borrow().len(), 7);
        let mut recovery = view(None);
        recovery.rows.push(PlanCatalogEntry {
            plan_id: "plan-active".into(),
            label: "Active build".into(),
            origin: revised.clone(),
            control: None,
            node_count: 0,
            state: "running".into(),
            counts: None,
            retirable: false,
            detail: None,
        });
        recovery.review = Some(Review {
            plan_id: "plan-active".into(),
            repair_failures: None,
            prepared_goal_checks: Vec::new(),
            graph: serde_json::json!({"tasks": []}),
            nodes: Vec::new(),
            retirement_digest: None,
        });
        recovery.plan_recovery = Some(PlanRecoveryView { offer: None });
        pane.render(Some(&revised), Some(recovery.clone()));
        select(&controls.list, "plan-active");
        assert_eq!(actions.borrow().len(), 7);
        controls.recovery_export.emit_clicked();
        assert!(
            matches!(&actions.borrow()[7], (8, Action::ExportRecovery { plan_id }) if plan_id == "plan-active")
        );
        let code = "1a".repeat(16);
        recovery.plan_recovery.as_mut().unwrap().offer = Some(PlanRecoveryCode {
            plan_id: "plan-active".into(),
            code: code.clone(),
        });
        pane.render(Some(&revised), Some(recovery.clone()));
        assert_eq!(controls.recovery_offer.text().as_str(), code);
        assert!(!controls.recovery_offer.is_editable());
        controls.recovery_cancel.emit_clicked();
        assert!(
            matches!(&actions.borrow()[8], (8, Action::CancelRecovery { plan_id }) if plan_id == "plan-active")
        );
        controls.recovery_code.set_text(&"AB".repeat(16));
        assert!(!controls.recovery_claim.is_sensitive());
        controls.recovery_claim.emit_clicked();
        assert_eq!(actions.borrow().len(), 9);
        let claim = "2b".repeat(16);
        controls.recovery_code.set_text(&claim);
        assert!(controls.recovery_claim.is_sensitive());
        controls.recovery_claim.emit_clicked();
        assert!(
            matches!(&actions.borrow()[9], (8, Action::ClaimRecovery { code }) if code == &claim)
        );
        recovery.pending = true;
        pane.render(Some(&revised), Some(recovery.clone()));
        controls.recovery_export.emit_clicked();
        controls.recovery_cancel.emit_clicked();
        controls.recovery_claim.emit_clicked();
        assert_eq!(actions.borrow().len(), 10);
        recovery.pending = false;
        recovery.plan_recovery = None;
        pane.render(Some(&revised), Some(recovery));
        assert!(
            controls.recovery_code.text().is_empty() && controls.recovery_offer.text().is_empty()
        );
        controls.recovery_claim.emit_clicked();
        assert_eq!(actions.borrow().len(), 10);
        controls.recovery_code.set_text(&claim);
        let next_scope = ContextRef {
            revision: 9,
            ..revised
        };
        pane.render(Some(&next_scope), Some(view(None)));
        assert!(
            controls.recovery_code.text().is_empty() && controls.recovery_offer.text().is_empty()
        );
        let mut reports = view(Some(RetainedReportsView {
            loaded: true,
            rows: vec![RetainedPlanReportEntry {
                plan_id: "plan-report-recovery".into(),
                label: None,
                report_digest: "c".repeat(64),
                available: false,
            }],
            recovery_supported: true,
            ..Default::default()
        }));
        pane.render(Some(&next_scope), Some(reports.clone()));
        select(&controls.report_list, "plan-report-recovery");
        assert!(!controls.read_report.is_sensitive());
        assert!(controls.report_recovery_export.is_sensitive());
        assert_eq!(actions.borrow().len(), 10);
        controls.report_recovery_export.emit_clicked();
        assert!(
            matches!(&actions.borrow()[10], (9, Action::ExportReportRecovery { plan_id }) if plan_id == "plan-report-recovery")
        );
        let report_code = "3c".repeat(16);
        reports.retained_reports.as_mut().unwrap().recovery_offer = Some(ReportRecoveryCode {
            plan_id: "plan-report-recovery".into(),
            report_digest: "c".repeat(64),
            code: report_code.clone(),
        });
        pane.render(Some(&next_scope), Some(reports.clone()));
        assert_eq!(controls.report_recovery_offer.text().as_str(), report_code);
        assert!(!controls.report_recovery_offer.is_editable());
        controls.report_list.widget.set_selected(0);
        assert!(controls.report_recovery_offer.text().is_empty());
        select(&controls.report_list, "plan-report-recovery");
        reports
            .retained_reports
            .as_mut()
            .unwrap()
            .recovery_offer
            .as_mut()
            .unwrap()
            .report_digest = "e".repeat(64);
        pane.render(Some(&next_scope), Some(reports.clone()));
        assert!(controls.report_recovery_offer.text().is_empty());
        controls.report_recovery_cancel.emit_clicked();
        assert_eq!(actions.borrow().len(), 11);
        reports
            .retained_reports
            .as_mut()
            .unwrap()
            .recovery_offer
            .as_mut()
            .unwrap()
            .report_digest = "c".repeat(64);
        pane.render(Some(&next_scope), Some(reports));
        controls.report_recovery_cancel.emit_clicked();
        assert!(
            matches!(&actions.borrow()[11], (9, Action::CancelReportRecovery { plan_id }) if plan_id == "plan-report-recovery")
        );
        let mut empty = view(Some(RetainedReportsView {
            recovery_supported: true,
            ..Default::default()
        }));
        pane.render(Some(&next_scope), Some(empty.clone()));
        controls.report_recovery_code.set_text(&"AA".repeat(16));
        assert!(!controls.report_recovery_claim.is_sensitive());
        controls.report_recovery_claim.emit_clicked();
        assert_eq!(actions.borrow().len(), 12);
        let claim_report = "4d".repeat(16);
        controls.report_recovery_code.set_text(&claim_report);
        assert!(
            controls.report_recovery_claim.is_sensitive(),
            "empty catalogue can recover access"
        );
        controls.report_recovery_claim.emit_clicked();
        assert!(
            matches!(&actions.borrow()[12], (9, Action::ClaimReportRecovery { code }) if code == &claim_report)
        );
        empty.pending = true;
        pane.render(Some(&next_scope), Some(empty.clone()));
        controls.report_recovery_claim.emit_clicked();
        assert_eq!(actions.borrow().len(), 13);
        empty.pending = false;
        let final_scope = ContextRef {
            revision: 10,
            ..next_scope
        };
        pane.render(Some(&final_scope), Some(empty.clone()));
        assert!(controls.report_recovery_code.text().is_empty());
        controls.report_recovery_code.set_text(&claim_report);
        empty.retained_reports.as_mut().unwrap().recovery_supported = false;
        pane.render(Some(&final_scope), Some(empty));
        assert!(
            controls.report_recovery_code.text().is_empty()
                && controls.report_recovery_offer.text().is_empty()
        );
        controls.report_recovery_export.emit_clicked();
        controls.report_recovery_claim.emit_clicked();
        assert_eq!(actions.borrow().len(), 13);
        window.close();
    }
}

fn row() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, 6)
}

fn label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.);
    label.set_wrap(true);
    label.set_max_width_chars(40);
    label.set_selectable(true);
    label
}

fn entry(name: &str, limit: i32) -> gtk::Entry {
    let input = gtk::Entry::new();
    input.set_placeholder_text(Some(name));
    input.set_max_length(limit);
    input.update_property(&[gtk::accessible::Property::Label(name)]);
    input
}

fn valid_recovery_code(code: &str) -> bool {
    code.len() == 32
        && code
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

struct Picker {
    widget: gtk::DropDown,
    ids: RefCell<Vec<String>>,
}

fn picker(name: &str) -> Picker {
    let widget = gtk::DropDown::from_strings(&[]);
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
    Picker {
        widget,
        ids: RefCell::default(),
    }
}

fn active(picker: &Picker) -> Option<String> {
    picker
        .ids
        .borrow()
        .get(picker.widget.selected() as usize)
        .filter(|id| !id.is_empty())
        .cloned()
}

fn select(picker: &Picker, id: &str) {
    let index = picker.ids.borrow().iter().position(|value| value == id);
    picker.widget.set_selected(index.unwrap_or_default() as u32);
}

fn fill(picker: &Picker, prompt: &str, values: &[(String, String)], preferred: Option<&str>) {
    let previous = preferred.map(str::to_owned).or_else(|| active(picker));
    let labels: Vec<_> = std::iter::once(prompt)
        .chain(values.iter().map(|(_, text)| text.as_str()))
        .collect();
    let ids = std::iter::once(String::new())
        .chain(values.iter().map(|(id, _)| id.clone()))
        .collect();
    *picker.ids.borrow_mut() = ids;
    picker
        .widget
        .set_model(Some(&gtk::StringList::new(&labels)));
    select(picker, previous.as_deref().unwrap_or_default());
}

fn connect(button: &gtk::Button, controls: &Rc<Controls>, action: impl Fn(&Controls) + 'static) {
    let weak = Rc::downgrade(controls);
    button.connect_clicked(move |_| {
        if let Some(controls) = weak.upgrade() {
            action(&controls);
        }
    });
}

impl PlanPane {
    pub(super) fn attach(parent: &gtk::Box, action: ActionSink) -> Self {
        let root = gtk::Expander::new(Some("Project plans"));
        root.set_visible(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.set_child(Some(&body));
        parent.append(&root);

        let controls = Rc::new(Controls {
            root,
            refresh: gtk::Button::with_label("Refresh plans"),
            list: picker("Saved plan"),
            review: gtk::Button::with_label("Review plan"),
            status: label(),
            graph: label(),
            repair_actions: gtk::Box::new(gtk::Orientation::Vertical, 4),
            repair_buttons: RefCell::new(Vec::new()),
            repair_signature: RefCell::new(String::new()),
            target: picker("Ready plan node"),
            suggestion: picker("Eva task suggestion"),
            suggestion_text: label(),
            bind: gtk::Button::with_label("Bind suggestion"),
            prepare: gtk::Button::with_label("Prepare task draft"),
            bound: label(),
            approve: gtk::Button::with_label("Approve task for this node"),
            confirm_retirement: gtk::CheckButton::with_label("Confirm retirement of reviewed plan"),
            retire: gtk::Button::with_label("Retire plan"),
            seal_report: gtk::Button::with_label("Seal report"),
            preview_retention: gtk::Button::with_label("Preview report retention"),
            retention_digest: label(),
            confirm_retention: gtk::CheckButton::with_label("Confirm report retention"),
            retire_retaining: gtk::Button::with_label("Retire and retain report"),
            retention_key: RefCell::default(),
            reports: gtk::Expander::new(Some("Retained reports")),
            load_reports: gtk::Button::with_label("Load retained reports"),
            report_list: picker("Retained plan report"),
            read_report: gtk::Button::with_label("Read retained report"),
            report_procedure: gtk::Button::with_label("Review procedure from report"),
            preview_release: gtk::Button::with_label("Preview access release"),
            release_digest: label(),
            confirm_release: gtk::CheckButton::with_label("Confirm release of report access"),
            release_report: gtk::Button::with_label("Release access"),
            release_key: RefCell::default(),
            report_recovery: gtk::Expander::new(Some("Report access recovery")),
            report_recovery_export: gtk::Button::with_label("Create report recovery code"),
            report_recovery_cancel: gtk::Button::with_label("Cancel report recovery code"),
            report_recovery_offer: entry("Saved report access recovery code", 32),
            report_recovery_code: entry("Report access recovery code", 32),
            report_recovery_claim: gtk::Button::with_label("Recover report access"),
            recovery: gtk::Expander::new(Some("Plan recovery")),
            recovery_export: gtk::Button::with_label("Create recovery code"),
            recovery_cancel: gtk::Button::with_label("Cancel recovery code"),
            recovery_offer: entry("Saved recovery code", 32),
            recovery_code: entry("Recovery code", 32),
            recovery_claim: gtk::Button::with_label("Recover plan"),
            report_status: label(),
            report_title: label(),
            report_scroll: gtk::ScrolledWindow::builder()
                .min_content_width(1)
                .min_content_height(160)
                .max_content_height(320)
                .propagate_natural_height(true)
                .build(),
            report_text: gtk::TextView::builder()
                .editable(false)
                .cursor_visible(false)
                .monospace(true)
                .wrap_mode(gtk::WrapMode::WordChar)
                .build(),
            transfer_address: entry("Plan receiver address", 2048),
            transfer_destination: entry("Destination pane address", 2048),
            transfer_export: gtk::Button::with_label("Create plan transfer code"),
            transfer_offer: entry("Plan transfer offer code", 128),
            transfer_code: entry("Plan transfer code", 128),
            transfer_claim: gtk::Button::with_label("Claim plan"),
            task_id: entry("Plan task ID", 128),
            role: picker("Plan task role"),
            goal: entry("Plan task goal", 4096),
            dependencies: entry("Plan dependencies", 4096),
            add: gtk::Button::with_label("Add task"),
            remove: gtk::Button::with_label("Remove last task"),
            save: gtk::Button::with_label("Save plan"),
            draft_summary: label(),
            draft: RefCell::default(),
            scope: RefCell::default(),
            view: RefCell::default(),
            signature: RefCell::default(),
            saved_plan: RefCell::default(),
            preferred_plan: RefCell::default(),
            binding_choices: RefCell::default(),
            report_choices: RefCell::default(),
            action,
            model_goal: gtk::Entry::builder()
                .placeholder_text("Goal for Eva's dependency draft")
                .build(),
            model_request: gtk::Button::with_label("Draft with Eva"),
            model_load: gtk::Button::with_label("Load reviewed draft into unsaved builder"),
            model_status: label(),
            model_error: RefCell::new(None),
            model_tasks: label(),
            model_view: RefCell::new(None),
            model_scope: RefCell::new(None),
            model_busy: std::cell::Cell::new(true),
            model_loaded: std::cell::Cell::new(false),
            model_action: RefCell::new(None),
        });
        let browse = row();
        browse.append(&controls.refresh);
        browse.append(&controls.list.widget);
        browse.append(&controls.review);
        body.append(&browse);
        body.append(&controls.status);
        body.append(&controls.graph);
        body.append(&controls.repair_actions);
        body.append(&controls.target.widget);
        body.append(&controls.suggestion.widget);
        body.append(&controls.suggestion_text);
        body.append(&controls.bind);
        body.append(&controls.prepare);
        body.append(&controls.bound);
        body.append(&controls.approve);
        body.append(&controls.confirm_retirement);
        body.append(&controls.retire);
        body.append(&controls.seal_report);
        body.append(&controls.preview_retention);
        controls
            .retention_digest
            .set_wrap_mode(gtk::pango::WrapMode::WordChar);
        body.append(&controls.retention_digest);
        body.append(&controls.confirm_retention);
        body.append(&controls.retire_retaining);

        let reports_panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        controls.reports.set_child(Some(&reports_panel));
        controls
            .report_text
            .update_property(&[gtk::accessible::Property::Label("Retained report contents")]);
        controls
            .report_scroll
            .set_child(Some(&controls.report_text));
        reports_panel.append(&controls.load_reports);
        reports_panel.append(&controls.report_list.widget);
        reports_panel.append(&controls.read_report);
        reports_panel.append(&controls.report_procedure);
        reports_panel.append(&controls.preview_release);
        reports_panel.append(&controls.release_digest);
        reports_panel.append(&controls.confirm_release);
        reports_panel.append(&controls.release_report);
        let report_recovery_panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        controls
            .report_recovery
            .set_child(Some(&report_recovery_panel));
        let report_recovery_note = label();
        report_recovery_note.set_text("Use this code after the original window disconnects.");
        controls.report_recovery_offer.set_editable(false);
        report_recovery_panel.append(&report_recovery_note);
        report_recovery_panel.append(&controls.report_recovery_export);
        report_recovery_panel.append(&controls.report_recovery_offer);
        report_recovery_panel.append(&controls.report_recovery_cancel);
        report_recovery_panel.append(&controls.report_recovery_code);
        report_recovery_panel.append(&controls.report_recovery_claim);
        reports_panel.append(&controls.report_recovery);
        reports_panel.append(&controls.report_status);
        reports_panel.append(&controls.report_title);
        reports_panel.append(&controls.report_scroll);
        body.append(&controls.reports);

        let recovery_panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        controls.recovery.set_child(Some(&recovery_panel));
        let recovery_note = label();
        recovery_note.set_text("Use this code after the owning pane disconnects.");
        controls.recovery_offer.set_editable(false);
        recovery_panel.append(&recovery_note);
        recovery_panel.append(&controls.recovery_export);
        recovery_panel.append(&controls.recovery_offer);
        recovery_panel.append(&controls.recovery_cancel);
        recovery_panel.append(&controls.recovery_code);
        recovery_panel.append(&controls.recovery_claim);
        body.append(&controls.recovery);

        let transfer = gtk::Expander::new(Some("Transfer plan control"));
        let transfer_panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        transfer.set_child(Some(&transfer_panel));
        controls.transfer_address.set_editable(false);
        controls.transfer_offer.set_editable(false);
        let address_label = label();
        address_label.set_text("Plan receiver address");
        transfer_panel.append(&address_label);
        transfer_panel.append(&controls.transfer_address);
        transfer_panel.append(&controls.transfer_destination);
        transfer_panel.append(&controls.transfer_export);
        transfer_panel.append(&controls.transfer_offer);
        transfer_panel.append(&controls.transfer_code);
        transfer_panel.append(&controls.transfer_claim);
        body.append(&transfer);

        let author = gtk::Expander::new(Some("Author a plan"));
        let form = gtk::Box::new(gtk::Orientation::Vertical, 4);
        author.set_child(Some(&form));
        body.append(&author);
        let roles: Vec<_> = ROLES
            .iter()
            .map(|(id, label)| (id.to_string(), label.to_string()))
            .collect();
        fill(&controls.role, "Choose a role", &roles, Some("coding"));
        form.append(&controls.model_goal);
        form.append(&controls.model_request);
        form.append(&controls.model_status);
        form.append(&controls.model_tasks);
        form.append(&controls.model_load);
        form.append(&controls.draft_summary);
        form.append(&controls.task_id);
        form.append(&controls.role.widget);
        form.append(&controls.goal);
        form.append(&controls.dependencies);
        let editing = row();
        editing.append(&controls.add);
        editing.append(&controls.remove);
        editing.append(&controls.save);
        form.append(&editing);

        connect(&controls.refresh, &controls, |c| {
            c.dispatch(Action::Catalog)
        });
        connect(&controls.load_reports, &controls, |c| {
            let available = c
                .view
                .borrow()
                .as_ref()
                .is_some_and(|view| !view.pending && view.retained_reports.is_some());
            if available {
                c.dispatch(Action::ListReports)
            }
        });
        connect(&controls.read_report, &controls, |c| {
            if let Some(plan_id) = c.available_report() {
                c.dispatch(Action::ReadReport { plan_id });
            }
        });
        connect(&controls.report_procedure, &controls, |c| {
            if let Some((plan_id, report_digest)) = c.report_procedure_selection() {
                c.dispatch(Action::ReviewReportProcedure {
                    plan_id,
                    report_digest,
                });
            }
        });
        connect(&controls.preview_release, &controls, |c| {
            if let Some(plan_id) = c.releasable_report() {
                c.dispatch(Action::PreviewReportRelease { plan_id });
            }
        });
        connect(&controls.release_report, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending)
                    .and_then(|view| c.release_approval(Some(view)))
                    .filter(|approval| {
                        c.confirm_release.is_active()
                            && c.release_key.borrow().as_ref()
                                == Some(&(
                                    approval.plan_id.clone(),
                                    approval.report_digest.clone(),
                                    approval.release_digest.clone(),
                                ))
                    })
                    .map(|approval| Action::ReleaseReport {
                        plan_id: approval.plan_id.clone(),
                        release_digest: approval.release_digest.clone(),
                    })
            };
            c.confirm_release.set_active(false);
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.report_recovery_export, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending)
                    .and_then(|view| view.retained_reports.as_ref())
                    .filter(|reports| reports.recovery_supported && reports.loaded)
                    .and_then(|reports| {
                        active(&c.report_list)
                            .filter(|id| reports.rows.iter().any(|row| &row.plan_id == id))
                    })
                    .map(|plan_id| Action::ExportReportRecovery { plan_id })
            };
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.report_recovery_cancel, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending)
                    .and_then(|view| c.report_recovery_offer(Some(view)))
                    .map(|offer| Action::CancelReportRecovery {
                        plan_id: offer.plan_id.clone(),
                    })
            };
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.report_recovery_claim, &controls, |c| {
            let available = c
                .view
                .borrow()
                .as_ref()
                .filter(|view| !view.pending)
                .and_then(|view| view.retained_reports.as_ref())
                .is_some_and(|reports| reports.recovery_supported)
                && c.scope
                    .borrow()
                    .as_ref()
                    .is_some_and(|scope| scope.project_id.is_some());
            let code = c.report_recovery_code.text().to_string();
            if available && valid_recovery_code(&code) {
                c.dispatch(Action::ClaimReportRecovery { code });
            }
        });
        connect(&controls.recovery_export, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending && view.plan_recovery.is_some())
                    .and_then(|view| c.selected_review(Some(view)))
                    .map(|review| Action::ExportRecovery {
                        plan_id: review.plan_id.clone(),
                    })
            };
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.recovery_cancel, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref().filter(|view| !view.pending).and_then(|view| {
                    let review = c.selected_review(Some(view))?;
                    view.plan_recovery
                        .as_ref()?
                        .offer
                        .as_ref()
                        .filter(|offer| offer.plan_id == review.plan_id)
                        .map(|offer| Action::CancelRecovery {
                            plan_id: offer.plan_id.clone(),
                        })
                })
            };
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.recovery_claim, &controls, |c| {
            let available = c
                .view
                .borrow()
                .as_ref()
                .is_some_and(|view| !view.pending && view.plan_recovery.is_some())
                && c.scope
                    .borrow()
                    .as_ref()
                    .is_some_and(|scope| scope.project_id.is_some());
            let code = c.recovery_code.text().to_string();
            if available && valid_recovery_code(&code) {
                c.dispatch(Action::ClaimRecovery { code });
            }
        });
        connect(&controls.review, &controls, |c| {
            if let Some(plan_id) = active(&c.list) {
                c.dispatch(Action::Review { plan_id });
            }
        });
        connect(&controls.prepare, &controls, |c| {
            if let Some(action) = c.preparation_action() {
                c.dispatch(action);
            }
        });
        connect(&controls.bind, &controls, |c| {
            let view = c.view.borrow();
            if let (Some(review), Some(node_id), Some(proposal)) = (
                c.selected_review(view.as_ref()),
                active(&c.target),
                c.selected_proposal(view.as_ref()),
            ) {
                c.dispatch(Action::Bind {
                    plan_id: review.plan_id.clone(),
                    node_id,
                    proposal_id: proposal.proposal_id.clone(),
                    proposal_digest: proposal.digest.clone(),
                });
            }
        });
        connect(&controls.approve, &controls, |c| {
            if let Some(binding) = c.view.borrow().as_ref().and_then(|v| v.binding.as_ref()) {
                c.dispatch(Action::Approve {
                    selection_id: binding.selection_id.clone(),
                });
            }
        });
        connect(&controls.retire, &controls, |c| {
            if !c.confirm_retirement.is_active() {
                return;
            }
            let view = c.view.borrow();
            if let Some(review) = c.selected_review(view.as_ref()) {
                if let Some(digest) = &review.retirement_digest {
                    c.confirm_retirement.set_active(false);
                    c.dispatch(Action::Retire {
                        plan_id: review.plan_id.clone(),
                        digest: digest.clone(),
                    });
                }
            }
        });
        connect(&controls.seal_report, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending && view.binding.is_none())
                    .and_then(|view| c.report_retention(Some(view)))
                    .filter(|retention| retention.can_seal)
                    .map(|retention| Action::SealReport {
                        plan_id: retention.plan_id.clone(),
                    })
            };
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.preview_retention, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending && view.binding.is_none())
                    .and_then(|view| c.report_retention(Some(view)))
                    .filter(|retention| retention.can_preview)
                    .map(|retention| Action::PreviewReportRetention {
                        plan_id: retention.plan_id.clone(),
                    })
            };
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.retire_retaining, &controls, |c| {
            let action = {
                let view = c.view.borrow();
                view.as_ref()
                    .filter(|view| !view.pending && view.binding.is_none())
                    .and_then(|view| c.report_retention(Some(view)))
                    .and_then(|retention| {
                        retention
                            .approval
                            .as_ref()
                            .map(|approval| (retention, approval))
                    })
                    .filter(|(retention, approval)| {
                        retention.can_preview
                            && c.confirm_retention.is_active()
                            && c.retention_key.borrow().as_ref()
                                == Some(&(
                                    retention.plan_id.clone(),
                                    approval.report_digest.clone(),
                                    approval.retention_digest.clone(),
                                ))
                    })
                    .map(|(retention, approval)| Action::RetireRetainingReport {
                        plan_id: retention.plan_id.clone(),
                        retention_digest: approval.retention_digest.clone(),
                    })
            };
            c.confirm_retention.set_active(false);
            if let Some(action) = action {
                c.dispatch(action);
            }
        });
        connect(&controls.transfer_export, &controls, |c| {
            if let Some(review) = c.selected_review(c.view.borrow().as_ref()) {
                c.dispatch(Action::Export {
                    plan_id: review.plan_id.clone(),
                    receiver_address: c.transfer_destination.text().to_string(),
                });
            }
        });
        connect(&controls.transfer_claim, &controls, |c| {
            c.dispatch(Action::Claim {
                code: c.transfer_code.text().to_string(),
            })
        });
        connect(&controls.model_request, &controls, |c| {
            c.update_buttons();
            if !c.model_request.is_sensitive() {
                return;
            }
            *c.model_error.borrow_mut() = None;
            if let (Some(scope), Some(action)) =
                (c.scope.borrow().as_ref(), c.model_action.borrow().as_ref())
            {
                if let Err(error) = action(scope.revision, c.model_goal.text().to_string()) {
                    c.model_status.set_text(&error);
                    *c.model_error.borrow_mut() = Some(error);
                }
            }
        });
        connect(&controls.model_load, &controls, |c| {
            c.update_buttons();
            if !c.model_load.is_sensitive() {
                return;
            }
            if let Some(model) = c.model_view.borrow().as_ref() {
                let combined = append_reviewed_tasks(&c.draft.borrow(), &model.tasks);
                match combined {
                    Ok(tasks) => {
                        *c.draft.borrow_mut() = tasks;
                        c.model_loaded.set(true);
                        c.render_draft();
                    }
                    Err(reason) => {
                        c.model_status.set_text(reason);
                        *c.model_error.borrow_mut() = Some(reason.into());
                    }
                }
                c.update_buttons();
            }
        });
        connect(&controls.add, &controls, Controls::add_task);
        connect(&controls.remove, &controls, |c| {
            c.draft.borrow_mut().pop();
            c.render_draft();
            c.update_buttons();
        });
        connect(&controls.save, &controls, |c| {
            c.dispatch(Action::Create {
                tasks: c.draft.borrow().clone(),
            })
        });

        for select in [&controls.list, &controls.target, &controls.suggestion] {
            let weak = Rc::downgrade(&controls);
            select.widget.connect_selected_notify(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.render_review();
                }
            });
        }
        let weak = Rc::downgrade(&controls);
        controls
            .report_list
            .widget
            .connect_selected_notify(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.update_buttons();
                }
            });
        let weak = Rc::downgrade(&controls);
        controls.confirm_retirement.connect_toggled(move |_| {
            if let Some(c) = weak.upgrade() {
                c.update_buttons();
            }
        });
        let weak = Rc::downgrade(&controls);
        controls.confirm_retention.connect_toggled(move |_| {
            if let Some(c) = weak.upgrade() {
                c.update_buttons();
            }
        });
        let weak = Rc::downgrade(&controls);
        controls.confirm_release.connect_toggled(move |_| {
            if let Some(c) = weak.upgrade() {
                c.update_buttons();
            }
        });
        for input in [
            &controls.model_goal,
            &controls.task_id,
            &controls.goal,
            &controls.dependencies,
            &controls.transfer_destination,
            &controls.transfer_code,
            &controls.recovery_code,
            &controls.report_recovery_code,
        ] {
            let weak = Rc::downgrade(&controls);
            input.connect_changed(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.update_buttons();
                }
            });
        }
        let weak = Rc::downgrade(&controls);
        controls.model_goal.connect_changed(move |_| {
            if let Some(c) = weak.upgrade() {
                *c.model_error.borrow_mut() = None;
                c.update_buttons();
            }
        });
        controls.update_buttons();
        Self(controls)
    }

    pub(super) fn set_draft_action(&self, action: DraftActionSink) {
        *self.0.model_action.borrow_mut() = Some(action);
    }

    pub(super) fn render_model(
        &self,
        scope: Option<&ContextRef>,
        view: Option<companion_host::plan_draft::PlanDraftView>,
        busy: bool,
    ) {
        let c = &self.0;
        if c.model_scope.borrow().as_ref() != scope {
            *c.model_scope.borrow_mut() = scope.cloned();
            c.model_goal.set_text("");
            c.model_loaded.set(false);
            *c.model_error.borrow_mut() = None;
        }
        if view.as_ref().is_none_or(|v| v.pending) {
            c.model_loaded.set(false);
        }
        let model_status = c.model_error.borrow().clone().unwrap_or_else(|| view.as_ref().map_or("Model tasks require review, Load, and a separate Save. No task runs automatically.", |v| v.status).into());
        if c.model_status.text().as_str() != model_status {
            c.model_status.set_text(&model_status);
        }
        let model_tasks = view
            .as_ref()
            .map(|v| {
                v.tasks
                    .iter()
                    .map(|t| {
                        format!(
                            "{} · {} · {} · depends on {}",
                            t.id,
                            t.role,
                            t.description,
                            t.dependencies.join(", ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if c.model_tasks.text().as_str() != model_tasks {
            c.model_tasks.set_text(&model_tasks);
        }
        *c.model_view.borrow_mut() = view;
        c.model_busy.set(busy);
        c.update_buttons();
    }

    pub(super) fn render(&self, scope: Option<&ContextRef>, view: Option<View>) {
        let c = &self.0;
        let new_origin = scope.zip(c.scope.borrow().as_ref()).is_none_or(|(a, b)| {
            a.host_id != b.host_id || a.pane_id != b.pane_id || a.project_id != b.project_id
        });
        let new_revision = c.scope.borrow().as_ref() != scope;
        *c.scope.borrow_mut() = scope.cloned();
        // The report body can be large. Compare the owned text directly and
        // serialize only metadata when deciding whether GTK needs an update.
        let old_view = c.view.borrow();
        let old_report = old_view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .and_then(|reports| reports.report.as_ref());
        let new_report = view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref())
            .and_then(|reports| reports.report.as_ref());
        let report_changed = new_revision
            || old_report.map(|report| (&report.plan_id, &report.text))
                != new_report.map(|report| (&report.plan_id, &report.text));
        drop(old_view);
        let signature = serde_json::to_string(&view.as_ref().map(|view| {
            (
                &view.project_id,
                &view.rows,
                view.loaded,
                view.pending,
                (view.preparation_supported, view.repair_supported),
                &view.status,
                &view.saved_plan,
                &view.review,
                &view.proposals,
                &view.binding,
                &view.receiver_address,
                &view.transfer,
                &view.report_retention,
                &view.plan_recovery,
                view.retained_reports.as_ref().map(|reports| {
                    (
                        reports.loaded,
                        &reports.rows,
                        &reports.status,
                        reports.release_supported,
                        &reports.release_approval,
                        reports.recovery_supported,
                        &reports.recovery_offer,
                        reports
                            .report
                            .as_ref()
                            .map(|report| (&report.plan_id, &report.procedure_digest)),
                    )
                }),
            )
        }))
        .expect("serialize plan work card metadata");
        if !new_revision && !report_changed && *c.signature.borrow() == signature {
            return;
        }
        *c.signature.borrow_mut() = signature;
        let saved = view.as_ref().and_then(|view| view.saved_plan.clone());
        let claimed = view
            .as_ref()
            .is_some_and(|view| view.status == "Plan claimed. Review it in this pane.")
            && c.view
                .borrow()
                .as_ref()
                .is_none_or(|view| view.status != "Plan claimed. Review it in this pane.");
        let new_save = saved.is_some() && *c.saved_plan.borrow() != saved;
        *c.saved_plan.borrow_mut() = saved.clone();
        let old_rows = c.catalog_rows();
        *c.view.borrow_mut() = view;
        c.root.set_visible(c.view.borrow().is_some());
        if new_origin || new_save {
            c.draft.borrow_mut().clear();
            c.clear_editor();
            c.render_draft();
            *c.preferred_plan.borrow_mut() = saved;
        }
        let rows = c.catalog_rows();
        if old_rows != rows || new_origin || new_save {
            let preferred = c.preferred_plan.borrow().clone();
            fill(&c.list, "Choose a plan", &rows, preferred.as_deref());
            if preferred
                .as_deref()
                .is_some_and(|id| rows.iter().any(|row| row.0 == id))
            {
                c.preferred_plan.borrow_mut().take();
            }
        }
        if new_revision {
            c.confirm_retirement.set_active(false);
            c.confirm_retention.set_active(false);
            c.retention_key.borrow_mut().take();
            c.transfer_destination.set_text("");
            c.transfer_code.set_text("");
            c.recovery_code.set_text("");
            c.recovery_offer.set_text("");
            c.recovery.set_expanded(false);
            c.clear_reports();
        } else if claimed {
            c.transfer_code.set_text("");
        }
        let view = c.view.borrow();
        c.status.set_text(view.as_ref().map_or("", |v| {
            if v.status.is_empty() && v.loaded && v.rows.is_empty() {
                "No saved plans in this project."
            } else {
                v.status.as_str()
            }
        }));
        drop(view);
        c.render_reports(report_changed);
        c.render_review();
    }
}

impl Controls {
    fn clear_reports(&self) {
        self.report_recovery_code.set_text("");
        self.report_recovery_offer.set_text("");
        self.report_recovery.set_expanded(false);
        self.release_key.borrow_mut().take();
        self.confirm_release.set_active(false);
        self.release_digest.set_text("");
        self.report_choices.borrow_mut().clear();
        fill(&self.report_list, "Choose a retained report", &[], None);
        self.report_text.buffer().set_text("");
        self.report_title.set_text("");
        self.report_status.set_text("");
        self.report_scroll.set_visible(false);
        self.report_title.set_visible(false);
        self.reports.set_expanded(false);
    }

    fn available_report(&self) -> Option<String> {
        let plan_id = active(&self.report_list)?;
        let view = self.view.borrow();
        let view = view.as_ref().filter(|view| !view.pending)?;
        view.retained_reports
            .as_ref()
            .filter(|reports| reports.loaded)?
            .rows
            .iter()
            .any(|row| row.plan_id == plan_id && row.available)
            .then_some(plan_id)
    }

    fn report_procedure_selection(&self) -> Option<(String, String)> {
        let plan_id = active(&self.report_list)?;
        self.scope.borrow().as_ref()?;
        let view = self.view.borrow();
        let reports = view
            .as_ref()
            .filter(|view| !view.pending)?
            .retained_reports
            .as_ref()?;
        let report = reports
            .report
            .as_ref()
            .filter(|report| report.plan_id == plan_id)?;
        let digest = report.procedure_digest.as_ref()?;
        (reports.loaded
            && digest.len() == 64
            && digest.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
            && reports
                .rows
                .iter()
                .any(|row| row.plan_id == plan_id && row.available && row.report_digest == *digest))
        .then(|| (plan_id, digest.clone()))
    }

    fn releasable_report(&self) -> Option<String> {
        let plan_id = active(&self.report_list)?;
        let view = self.view.borrow();
        let reports = view
            .as_ref()
            .filter(|view| !view.pending)?
            .retained_reports
            .as_ref()?;
        (reports.release_supported
            && reports.loaded
            && reports.rows.iter().any(|row| row.plan_id == plan_id))
        .then_some(plan_id)
    }

    fn release_approval<'a>(&self, view: Option<&'a View>) -> Option<&'a ReportReleaseApproval> {
        let plan_id = active(&self.report_list)?;
        let reports = view?
            .retained_reports
            .as_ref()
            .filter(|reports| reports.release_supported && reports.loaded)?;
        reports.release_approval.as_ref().filter(|approval| {
            approval.plan_id == plan_id
                && reports.rows.iter().any(|row| {
                    row.plan_id == approval.plan_id && row.report_digest == approval.report_digest
                })
        })
    }

    fn report_recovery_offer<'a>(&self, view: Option<&'a View>) -> Option<&'a ReportRecoveryCode> {
        let plan_id = active(&self.report_list)?;
        let reports = view?
            .retained_reports
            .as_ref()
            .filter(|reports| reports.recovery_supported && reports.loaded)?;
        reports.recovery_offer.as_ref().filter(|offer| {
            offer.plan_id == plan_id
                && reports.rows.iter().any(|row| {
                    row.plan_id == offer.plan_id && row.report_digest == offer.report_digest
                })
        })
    }

    fn render_reports(&self, report_changed: bool) {
        let view = self.view.borrow();
        let reports = view
            .as_ref()
            .and_then(|view| view.retained_reports.as_ref());
        self.reports.set_visible(reports.is_some());
        let Some(reports) = reports else {
            drop(view);
            self.clear_reports();
            return;
        };
        let rows: Vec<_> = reports
            .rows
            .iter()
            .map(|report| {
                (
                    report.plan_id.clone(),
                    if report.available {
                        report.plan_id.clone()
                    } else {
                        format!("{} · unavailable", report.plan_id)
                    },
                )
            })
            .collect();
        let choices = serde_json::to_string(&rows).expect("retained report options");
        if *self.report_choices.borrow() != choices {
            *self.report_choices.borrow_mut() = choices;
            fill(&self.report_list, "Choose a retained report", &rows, None);
        }
        self.report_status.set_text(
            if reports.status.is_empty() && reports.loaded && rows.is_empty() {
                "No retained reports in this pane."
            } else {
                &reports.status
            },
        );
        if report_changed {
            if let Some(report) = &reports.report {
                self.report_title
                    .set_text(&format!("Report {}", report.plan_id));
                self.report_text.buffer().set_text(report.text.as_ref());
            } else {
                self.report_title.set_text("");
                self.report_text.buffer().set_text("");
            }
        }
        self.report_title.set_visible(reports.report.is_some());
        self.report_scroll.set_visible(reports.report.is_some());
    }

    fn dispatch(&self, action: Action) {
        if let Some(scope) = self.scope.borrow().as_ref() {
            if let Err(error) = (self.action)(scope.revision, action) {
                self.status.set_text(&error);
            }
        }
    }

    fn catalog_rows(&self) -> Vec<(String, String)> {
        self.view.borrow().as_ref().map_or_else(Vec::new, |view| {
            view.rows
                .iter()
                .map(|row| {
                    (
                        row.plan_id.clone(),
                        format!("{} · {}", row.label, row.state),
                    )
                })
                .collect()
        })
    }

    fn selected_review<'a>(&self, view: Option<&'a View>) -> Option<&'a Review> {
        let plan = active(&self.list)?;
        view?
            .review
            .as_ref()
            .filter(|review| review.plan_id == plan)
    }

    fn report_retention<'a>(&self, view: Option<&'a View>) -> Option<&'a ReportRetentionView> {
        let review = self.selected_review(view)?;
        view?
            .report_retention
            .as_ref()
            .filter(|retention| retention.plan_id == review.plan_id)
    }

    fn preparation_action(&self) -> Option<Action> {
        let view = self.view.borrow();
        let view = view.as_ref()?;
        let scope = self.scope.borrow();
        let scope = scope.as_ref()?;
        if scope.project_id.as_deref() != Some(view.project_id.as_str()) {
            return None;
        }
        let review = self.selected_review(Some(view))?;
        let node_id = active(&self.target)?;
        let ready = review
            .nodes
            .iter()
            .any(|n| n.node_id == node_id && n.state == "ready");
        if !preparation_allowed(
            view.preparation_supported,
            view.pending,
            view.binding.as_ref().map(|b| b.prepared),
            ready,
        ) {
            return None;
        }
        Some(Action::PrepareNode {
            plan_id: review.plan_id.clone(),
            node_id,
        })
    }

    fn selected_proposal<'a>(&self, view: Option<&'a View>) -> Option<&'a Proposal> {
        let choice = active(&self.suggestion)?;
        view?
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == choice)
    }

    fn render_review(self: &Rc<Self>) {
        let view = self.view.borrow();
        let review = self.selected_review(view.as_ref());
        let nodes: Vec<_> = review
            .into_iter()
            .flat_map(|review| &review.nodes)
            .filter(|node| node.state == "ready")
            .map(|node| (node.node_id.clone(), node.node_id.clone()))
            .collect();
        let proposals: Vec<_> = view
            .as_ref()
            .into_iter()
            .flat_map(|v| &v.proposals)
            .map(|p| (p.proposal_id.clone(), p.title.clone()))
            .collect();
        let key = serde_json::to_string(&(review.map(|r| &r.plan_id), &nodes, &proposals))
            .expect("review options");
        if *self.binding_choices.borrow() != key {
            *self.binding_choices.borrow_mut() = key;
            drop(view);
            fill(&self.target, "Choose a ready node", &nodes, None);
            fill(
                &self.suggestion,
                "Choose a task suggestion",
                &proposals,
                None,
            );
            self.confirm_retirement.set_active(false);
        } else {
            drop(view);
        }

        let view = self.view.borrow();
        let review = self.selected_review(view.as_ref());
        self.graph.set_visible(review.is_some());
        let graph = review.map_or_else(String::new, |review| {
            review
                .nodes
                .iter()
                .map(|node| {
                    let detail = review.graph["tasks"].as_array().and_then(|tasks| {
                        tasks
                            .iter()
                            .find(|task| task["id"].as_str() == Some(&node.node_id))
                    });
                    let mut lines = vec![format!("{} · {}", node.node_id, node.state)];
                    if let Some(task) = detail {
                        if let Some(description) = task["description"].as_str() {
                            lines.push(description.into());
                        }
                        if let Some(role) = task["role"].as_str() {
                            lines.push(role.into());
                        }
                        if let Some(dependencies) = task["dependencies"].as_array() {
                            let names: Vec<_> = dependencies
                                .iter()
                                .filter_map(serde_json::Value::as_str)
                                .collect();
                            if !names.is_empty() {
                                lines.push(format!("Depends on {}", names.join(", ")));
                            }
                        }
                    }
                    if let Some(operation) = &node.operation_id {
                        lines.push(format!("Operation {operation}"));
                    }
                    if let Some(label) = review.prepared_goal_label(node) {
                        lines.push(label.into());
                    }
                    if let Some(proof) = &node.proof {
                        lines.push(serde_json::to_string_pretty(proof).expect("execution proof"));
                    }
                    lines.join("\n")
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        });
        if self.graph.text() != graph {
            self.graph.set_text(&graph);
        }
        drop(view);
        self.render_repair_actions();
        self.update_buttons();
    }

    fn repair_identity(&self) -> String {
        let view = self.view.borrow();
        serde_json::to_string(&(
            self.scope.borrow().as_ref(),
            view.as_ref().is_some_and(|v| v.repair_supported),
            self.selected_review(view.as_ref()),
        ))
        .expect("reviewed repair identity")
    }

    fn render_repair_actions(self: &Rc<Self>) {
        let identity = Rc::new(self.repair_identity());
        if *self.repair_signature.borrow() == *identity {
            return;
        }
        *self.repair_signature.borrow_mut() = (*identity).clone();
        self.repair_buttons.borrow_mut().clear();
        while let Some(child) = self.repair_actions.first_child() {
            self.repair_actions.remove(&child);
        }
        let Some(scope) = self.scope.borrow().clone() else {
            return;
        };
        let view = self.view.borrow();
        let Some(view) = view.as_ref().filter(|v| v.repair_supported) else {
            return;
        };
        let Some(review) = self.selected_review(Some(view)) else {
            return;
        };
        for node in review
            .nodes
            .iter()
            .filter(|node| review.can_propose_repair(node))
        {
            let button = gtk::Button::with_label("Prepare repair proposal");
            button.set_tooltip_text(Some(&format!(
                "Reviewed failed verification: {}",
                node.node_id
            )));
            let line = row();
            line.append(&gtk::Label::new(Some(&node.node_id)));
            if let Some(failure) = review.repair_failure(node) {
                let label = gtk::Label::new(Some(&format!(
                    "Validation attempt {} failed (exit {})",
                    failure.validation_attempt, failure.exit_code
                )));
                label.set_wrap(true);
                label.set_xalign(0.0);
                label.set_selectable(true);
                line.append(&label);
            }
            line.append(&button);
            let weak = Rc::downgrade(self);
            let expected_scope = scope.clone();
            let expected_identity = identity.clone();
            let plan_id = review.plan_id.clone();
            let node_id = node.node_id.clone();
            button.connect_clicked(move |_| {
                let Some(c) = weak.upgrade() else {
                    return;
                };
                if c.scope.borrow().as_ref() != Some(&expected_scope)
                    || c.repair_identity() != *expected_identity
                {
                    return;
                }
                let valid = {
                    let view = c.view.borrow();
                    view.as_ref()
                        .filter(|v| v.repair_supported && !v.pending)
                        .and_then(|v| c.selected_review(Some(v)))
                        .filter(|r| r.plan_id == plan_id)
                        .is_some_and(|r| {
                            r.nodes
                                .iter()
                                .any(|n| n.node_id == node_id && r.can_propose_repair(n))
                        })
                };
                if valid {
                    c.dispatch(Action::ProposeRepair {
                        plan_id: plan_id.clone(),
                        node_id: node_id.clone(),
                    });
                }
            });
            self.repair_buttons.borrow_mut().push(button);
            self.repair_actions.append(&line);
        }
    }

    fn update_buttons(&self) {
        let scoped = self
            .scope
            .borrow()
            .as_ref()
            .is_some_and(|s| s.project_id.is_some());
        let loaded = self
            .view
            .borrow()
            .as_ref()
            .is_some_and(|v| v.loaded && !v.pending);
        let model = self.model_view.borrow();
        let busy_model = self.model_busy.get() || model.as_ref().is_some_and(|v| v.pending);
        self.model_goal.set_sensitive(scoped && !busy_model);
        self.model_request.set_sensitive(
            scoped
                && loaded
                && !busy_model
                && self.model_action.borrow().is_some()
                && !self.model_goal.text().trim().is_empty(),
        );
        let loadable = model
            .as_ref()
            .map(|v| append_reviewed_tasks(&self.draft.borrow(), &v.tasks));
        self.model_load.set_sensitive(
            scoped
                && loaded
                && !busy_model
                && !self.model_loaded.get()
                && loadable.as_ref().is_some_and(|result| result.is_ok()),
        );
        self.model_load.set_tooltip_text(
            loadable
                .as_ref()
                .and_then(|result| result.as_ref().err().copied()),
        );
        let view = self.view.borrow();
        let view = view.as_ref();
        let busy = view.is_none_or(|view| view.pending);
        for button in self.repair_buttons.borrow().iter() {
            button.set_sensitive(!busy && view.is_some_and(|v| v.repair_supported));
        }

        let reports = view.and_then(|view| view.retained_reports.as_ref());
        self.load_reports.set_sensitive(!busy && reports.is_some());
        self.report_list
            .widget
            .set_sensitive(!busy && reports.is_some_and(|reports| !reports.rows.is_empty()));
        self.read_report.set_sensitive(
            !busy
                && reports.is_some_and(|reports| {
                    reports.loaded
                        && active(&self.report_list).is_some_and(|id| {
                            reports
                                .rows
                                .iter()
                                .any(|row| row.plan_id == id && row.available)
                        })
                }),
        );
        self.report_procedure.set_visible(
            reports
                .and_then(|reports| reports.report.as_ref())
                .is_some_and(|report| report.procedure_digest.is_some()),
        );
        self.report_procedure
            .set_sensitive(self.report_procedure_selection().is_some());
        let release_supported = reports.is_some_and(|reports| reports.release_supported);
        let approval = self.release_approval(view);
        let release_key = approval.map(|approval| {
            (
                approval.plan_id.clone(),
                approval.report_digest.clone(),
                approval.release_digest.clone(),
            )
        });
        if *self.release_key.borrow() != release_key {
            *self.release_key.borrow_mut() = release_key;
            self.confirm_release.set_active(false);
        }
        self.preview_release.set_visible(release_supported);
        self.preview_release.set_sensitive(
            !busy
                && release_supported
                && reports.is_some_and(|reports| {
                    reports.loaded
                        && active(&self.report_list)
                            .is_some_and(|id| reports.rows.iter().any(|row| row.plan_id == id))
                }),
        );
        self.release_digest.set_visible(approval.is_some());
        self.release_digest
            .set_text(&approval.map_or_else(String::new, |approval| {
                format!("Report SHA-256\n{}", approval.report_digest)
            }));
        self.confirm_release.set_visible(approval.is_some());
        self.confirm_release
            .set_sensitive(!busy && approval.is_some());
        self.release_report.set_visible(approval.is_some());
        self.release_report
            .set_sensitive(!busy && approval.is_some() && self.confirm_release.is_active());
        let review = self.selected_review(view);
        let report_recovery_supported = reports.is_some_and(|reports| reports.recovery_supported);
        let report_offer = self.report_recovery_offer(view);
        self.report_recovery.set_visible(report_recovery_supported);
        if !report_recovery_supported {
            if !self.report_recovery_code.text().is_empty() {
                self.report_recovery_code.set_text("");
            }
            self.report_recovery.set_expanded(false);
        }
        let report_code = report_offer.map_or("", |offer| offer.code.as_str());
        if self.report_recovery_offer.text().as_str() != report_code {
            self.report_recovery_offer.set_text(report_code);
        }
        self.report_recovery_offer
            .set_visible(report_offer.is_some());
        self.report_recovery_export.set_sensitive(
            !busy
                && report_recovery_supported
                && reports.is_some_and(|reports| {
                    reports.loaded
                        && active(&self.report_list)
                            .is_some_and(|id| reports.rows.iter().any(|row| row.plan_id == id))
                }),
        );
        self.report_recovery_cancel
            .set_visible(report_offer.is_some());
        self.report_recovery_cancel
            .set_sensitive(!busy && report_offer.is_some());
        self.report_recovery_code
            .set_sensitive(!busy && report_recovery_supported);
        self.report_recovery_claim.set_sensitive(
            !busy
                && report_recovery_supported
                && self
                    .scope
                    .borrow()
                    .as_ref()
                    .is_some_and(|scope| scope.project_id.is_some())
                && valid_recovery_code(self.report_recovery_code.text().as_str()),
        );
        let recovery = view.and_then(|view| view.plan_recovery.as_ref());
        self.recovery.set_visible(recovery.is_some());
        if recovery.is_none() {
            if !self.recovery_code.text().is_empty() {
                self.recovery_code.set_text("");
            }
            self.recovery.set_expanded(false);
        }
        let offer = recovery
            .and_then(|recovery| recovery.offer.as_ref())
            .filter(|offer| review.is_some_and(|review| review.plan_id == offer.plan_id));
        let code = offer.map_or("", |offer| offer.code.as_str());
        if self.recovery_offer.text().as_str() != code {
            self.recovery_offer.set_text(code);
        }
        self.recovery_offer.set_visible(offer.is_some());
        self.recovery_export
            .set_sensitive(!busy && recovery.is_some() && review.is_some());
        self.recovery_cancel.set_visible(offer.is_some());
        self.recovery_cancel.set_sensitive(!busy && offer.is_some());
        self.recovery_code
            .set_sensitive(!busy && recovery.is_some());
        self.recovery_claim.set_sensitive(
            !busy
                && recovery.is_some()
                && self
                    .scope
                    .borrow()
                    .as_ref()
                    .is_some_and(|scope| scope.project_id.is_some())
                && valid_recovery_code(self.recovery_code.text().as_str()),
        );
        let binding = view
            .and_then(|view| view.binding.as_ref())
            .filter(|binding| {
                review.is_some_and(|review| review.plan_id == binding.plan_id)
                    && (!binding.prepared || view.is_some_and(|v| v.preparation_supported))
            });
        let possible = review.is_some_and(|r| r.nodes.iter().any(|node| node.state == "ready"))
            && view.is_some_and(|v| !v.proposals.is_empty());
        self.refresh.set_sensitive(!busy);
        self.list
            .widget
            .set_sensitive(!busy && view.is_some_and(|v| !v.rows.is_empty()));
        self.review
            .set_sensitive(!busy && active(&self.list).is_some());
        let choose = possible && binding.is_none();
        let can_prepare = view.is_some_and(|v| v.preparation_supported)
            && review.is_some()
            && view.is_some_and(|v| v.binding.as_ref().is_none_or(|b| b.prepared));
        self.prepare
            .set_visible(view.is_some_and(|v| v.preparation_supported) && review.is_some());
        self.prepare
            .set_sensitive(self.preparation_action().is_some());
        self.target.widget.set_visible(choose || can_prepare);
        self.suggestion.widget.set_visible(choose);
        self.bind.set_visible(choose);
        self.target
            .widget
            .set_sensitive((choose || can_prepare) && !busy);
        self.suggestion.widget.set_sensitive(choose && !busy);
        let proposal = self.selected_proposal(view);
        self.suggestion_text
            .set_visible(choose && proposal.is_some());
        self.suggestion_text
            .set_text(proposal.map_or("", |proposal| proposal.text.as_str()));
        self.bind.set_sensitive(
            choose
                && !busy
                && view.is_some_and(|v| v.binding.is_none())
                && active(&self.target).is_some()
                && proposal.is_some(),
        );
        self.bound.set_visible(binding.is_some());
        self.bound
            .set_text(&binding.map_or_else(String::new, |binding| {
                format!("Bound to {}\n\n{}", binding.node_id, binding.text)
            }));
        self.approve.set_visible(binding.is_some());
        self.approve.set_sensitive(!busy && binding.is_some());
        let can_retire = review.is_some_and(|r| r.retirement_digest.is_some()) && binding.is_none();
        self.confirm_retirement.set_visible(can_retire);
        self.confirm_retirement.set_sensitive(!busy && can_retire);
        self.retire.set_visible(can_retire);
        self.retire
            .set_sensitive(!busy && can_retire && self.confirm_retirement.is_active());
        let retention = self.report_retention(view);
        let approval = retention.and_then(|retention| retention.approval.as_ref());
        let key = retention
            .filter(|retention| retention.can_preview)
            .and_then(|retention| {
                retention.approval.as_ref().map(|approval| {
                    (
                        retention.plan_id.clone(),
                        approval.report_digest.clone(),
                        approval.retention_digest.clone(),
                    )
                })
            });
        if *self.retention_key.borrow() != key {
            *self.retention_key.borrow_mut() = key;
            self.confirm_retention.set_active(false);
        }
        self.seal_report.set_visible(retention.is_some());
        self.preview_retention.set_visible(retention.is_some());
        self.seal_report.set_sensitive(
            !busy && binding.is_none() && retention.is_some_and(|retention| retention.can_seal),
        );
        self.preview_retention.set_sensitive(
            !busy && binding.is_none() && retention.is_some_and(|retention| retention.can_preview),
        );
        self.retention_digest.set_visible(approval.is_some());
        self.retention_digest
            .set_text(&approval.map_or_else(String::new, |approval| {
                format!("Report SHA-256\n{}", approval.report_digest)
            }));
        self.confirm_retention.set_visible(approval.is_some());
        self.confirm_retention.set_sensitive(
            !busy
                && binding.is_none()
                && approval.is_some()
                && retention.is_some_and(|retention| retention.can_preview),
        );
        self.retire_retaining.set_visible(approval.is_some());
        self.retire_retaining.set_sensitive(
            !busy
                && binding.is_none()
                && approval.is_some()
                && retention.is_some_and(|retention| retention.can_preview)
                && self.confirm_retention.is_active(),
        );
        let address = view.map_or("", |view| view.receiver_address.as_str());
        if self.transfer_address.text().as_str() != address {
            self.transfer_address.set_text(address);
        }
        let offer = view
            .and_then(|view| view.transfer.as_ref())
            .filter(|offer| review.is_some_and(|review| review.plan_id == offer.plan_id));
        self.transfer_offer.set_visible(offer.is_some());
        let code = offer.map_or("", |offer| offer.code.as_str());
        if self.transfer_offer.text().as_str() != code {
            self.transfer_offer.set_text(code);
        }
        self.transfer_destination.set_sensitive(!busy);
        self.transfer_code.set_sensitive(!busy);
        self.transfer_export.set_sensitive(
            !busy && review.is_some() && !self.transfer_destination.text().trim().is_empty(),
        );
        self.transfer_claim
            .set_sensitive(!busy && !self.transfer_code.text().trim().is_empty());

        let draft_size = self.draft.borrow().len();
        let unfinished = [&self.task_id, &self.goal, &self.dependencies]
            .iter()
            .any(|entry| !entry.text().trim().is_empty());
        self.add.set_sensitive(
            !busy
                && draft_size < 32
                && !self.task_id.text().trim().is_empty()
                && !self.goal.text().trim().is_empty(),
        );
        self.remove.set_sensitive(!busy && draft_size > 0);
        self.save.set_sensitive(
            !busy && view.is_some_and(|v| v.loaded) && draft_size > 0 && !unfinished,
        );
        for input in [&self.task_id, &self.goal, &self.dependencies] {
            input.set_sensitive(!busy);
        }
        self.role.widget.set_sensitive(!busy);
    }

    fn add_task(&self) {
        let id = self.task_id.text().trim().to_owned();
        let description = self.goal.text().trim().to_owned();
        if id.is_empty()
            || description.is_empty()
            || self.draft.borrow().iter().any(|task| task.id == id)
        {
            self.status
                .set_text("Give each task a unique ID and a goal.");
            return;
        }
        let dependencies = self
            .dependencies
            .text()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        self.draft.borrow_mut().push(DraftTask {
            id,
            role: active(&self.role).unwrap_or_else(|| "coding".into()),
            description,
            dependencies,
        });
        self.clear_editor();
        self.render_draft();
        self.update_buttons();
        self.task_id.grab_focus();
    }

    fn clear_editor(&self) {
        for entry in [&self.task_id, &self.goal, &self.dependencies] {
            entry.set_text("");
        }
        select(&self.role, "coding");
    }

    fn render_draft(&self) {
        let lines = self
            .draft
            .borrow()
            .iter()
            .map(|task| {
                let suffix = if task.dependencies.is_empty() {
                    String::new()
                } else {
                    format!(" · depends on {}", task.dependencies.join(", "))
                };
                format!("{} · {} · {}{suffix}", task.id, task.role, task.description)
            })
            .collect::<Vec<_>>();
        self.draft_summary.set_visible(!lines.is_empty());
        self.draft_summary.set_text(&lines.join("\n"));
    }
}
