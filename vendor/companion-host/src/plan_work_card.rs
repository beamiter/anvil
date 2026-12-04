//! Project-bound plan authoring, evidence review and explicit retirement.
use crate::{
    plan_review::{PlanController, PlanReviewError},
    plan_selection::PlanSelectionController,
    CognitionProposal, ContextRef, PlanCatalogEntry, PlanNodeView, ProposalChange, Reply, Request,
    SharedHost,
};
use companion_client::plan_reports::{report_digest_valid, ReportBuffer, ReportCatalogBuffer};
use companion_protocol::{
    PlanRecoveryAction, PlanReportAction, PlanReportRecoveryAction, PlanReportReleaseAction,
    RetainedPlanReportEntry,
};
use serde::{Deserialize, Serialize, Serializer};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_TASKS: usize = 32;
const MAX_GRAPH_BYTES: usize = 16 * 1024;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Catalog,
    ListReports,
    ReadReport {
        plan_id: String,
    },
    ReviewReportProcedure {
        plan_id: String,
        report_digest: String,
    },
    PreviewReportRelease {
        plan_id: String,
    },
    ReleaseReport {
        plan_id: String,
        release_digest: String,
    },
    ExportReportRecovery {
        plan_id: String,
    },
    CancelReportRecovery {
        plan_id: String,
    },
    ClaimReportRecovery {
        code: String,
    },
    SealReport {
        plan_id: String,
    },
    PreviewReportRetention {
        plan_id: String,
    },
    RetireRetainingReport {
        plan_id: String,
        retention_digest: String,
    },
    Create {
        tasks: Vec<DraftTask>,
    },
    Review {
        plan_id: String,
    },
    PrepareNode {
        plan_id: String,
        node_id: String,
    },
    ProposeRepair {
        plan_id: String,
        node_id: String,
    },
    Bind {
        plan_id: String,
        node_id: String,
        proposal_id: String,
        proposal_digest: String,
    },
    Approve {
        selection_id: String,
    },
    Export {
        plan_id: String,
        receiver_address: String,
    },
    Claim {
        code: String,
    },
    ExportRecovery {
        plan_id: String,
    },
    CancelRecovery {
        plan_id: String,
    },
    ClaimRecovery {
        code: String,
    },
    Retire {
        plan_id: String,
        digest: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftTask {
    pub id: String,
    pub role: String,
    pub description: String,
    pub dependencies: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct View {
    pub project_id: String,
    pub rows: Vec<PlanCatalogEntry>,
    pub loaded: bool,
    pub pending: bool,
    #[serde(skip_serializing_if = "flag_off")]
    pub repair_supported: bool,
    #[serde(skip_serializing_if = "flag_off")]
    pub preparation_supported: bool,
    pub status: String,
    pub saved_plan: Option<String>,
    pub review: Option<Review>,
    pub proposals: Vec<Proposal>,
    pub binding: Option<Binding>,
    pub receiver_address: String,
    pub transfer: Option<TransferCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_recovery: Option<PlanRecoveryView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained_reports: Option<RetainedReportsView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_retention: Option<ReportRetentionView>,
}

#[derive(Clone, Serialize)]
pub struct ReportRetentionView {
    pub plan_id: String,
    pub can_seal: bool,
    pub can_preview: bool,
    pub approval: Option<ReportRetentionApproval>,
}

#[derive(Clone, Serialize)]
pub struct ReportRetentionApproval {
    pub report_digest: String,
    pub retention_digest: String,
}

struct PreparedRetention {
    context: ContextRef,
    generation: u64,
    plan_id: String,
    retirement_digest: String,
    approval: ReportRetentionApproval,
}

#[derive(Clone, Default, Serialize)]
pub struct RetainedReportsView {
    pub loaded: bool,
    pub rows: Vec<RetainedPlanReportEntry>,
    pub report: Option<RetainedReportView>,
    pub status: String,
    #[serde(skip_serializing_if = "flag_off")]
    pub release_supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_approval: Option<ReportReleaseApproval>,
    #[serde(skip_serializing_if = "flag_off")]
    pub recovery_supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_offer: Option<ReportRecoveryCode>,
}

#[derive(Clone, Serialize)]
pub struct ReportRecoveryCode {
    pub plan_id: String,
    pub report_digest: String,
    pub code: String,
}

#[derive(Clone, Serialize)]
pub struct ReportReleaseApproval {
    pub plan_id: String,
    pub report_digest: String,
    pub release_digest: String,
}

#[derive(Clone, Serialize)]
pub struct RetainedReportView {
    pub plan_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub procedure_digest: Option<String>,
    #[serde(serialize_with = "serialize_report_text")]
    pub text: Arc<str>,
}

fn serialize_report_text<S: Serializer>(text: &Arc<str>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(text)
}

#[derive(Clone, Serialize)]
pub struct TransferCode {
    pub plan_id: String,
    pub code: String,
    #[serde(skip)]
    expires: Instant,
}

#[derive(Clone, Serialize)]
pub struct PlanRecoveryView {
    pub offer: Option<PlanRecoveryCode>,
}

#[derive(Clone, Serialize)]
pub struct PlanRecoveryCode {
    pub plan_id: String,
    pub code: String,
}

struct ScopedRecoveryOffer {
    offer: PlanRecoveryCode,
    context: ContextRef,
    generation: u64,
}

#[derive(Clone, Serialize)]
pub struct Proposal {
    pub proposal_id: String,
    pub digest: String,
    pub title: String,
    pub text: String,
}

struct PreparedBinding {
    context: ContextRef,
    generation: u64,
    withdrawal_generation: u64,
    evidence_digest: String,
    selection_id: String,
}

struct BindIntent {
    plan_id: String,
    node_id: String,
    proposal_id: String,
    proposal_digest: String,
    text: String,
}

#[derive(Clone, Serialize)]
pub struct Binding {
    pub selection_id: String,
    pub plan_id: String,
    pub node_id: String,
    #[serde(skip)]
    proposal_id: String,
    #[serde(skip)]
    proposal_digest: String,
    pub text: String,
    #[serde(skip_serializing_if = "flag_off")]
    pub prepared: bool,
}

#[derive(Clone, Serialize)]
pub struct Review {
    pub plan_id: String,
    pub graph: serde_json::Value,
    pub nodes: Vec<PlanNodeView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub prepared_goal_checks: Vec<crate::PreparedGoalCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repair_failures: Option<Vec<crate::PlanRepairFailure>>,
    pub retirement_digest: Option<String>,
}

impl Review {
    /// Display a repair control for a current reviewed node with an executor task.
    pub fn can_propose_repair(&self, node: &PlanNodeView) -> bool {
        self.nodes.contains(node)
            && match &self.repair_failures {
                Some(_) => self.repair_failure(node).is_some(),
                None => repair_candidate(node),
            }
    }

    pub fn repair_failure(&self, node: &PlanNodeView) -> Option<&crate::PlanRepairFailure> {
        if !self.nodes.contains(node) || !repair_candidate(node) {
            return None;
        }
        self.repair_failures.as_ref()?.iter().find(|failure| {
            failure.node_id == node.node_id
                && node.operation_id.as_deref() == Some(failure.operation_id.as_str())
        })
    }
    pub fn prepared_goal_label(&self, node: &PlanNodeView) -> Option<&'static str> {
        let operation = node.operation_id.as_deref()?;
        node.proof.as_ref()?;
        self.prepared_goal_checks
            .iter()
            .find(|check| check.node_id == node.node_id && check.operation_id == operation)
            .map(|check| match check.verdict {
                crate::PreparedGoalVerdict::Awaiting => "Saved goal check pending",
                crate::PreparedGoalVerdict::Matched => "Saved goal matches",
                crate::PreparedGoalVerdict::Mismatch => "Saved goal differs",
            })
    }
}

#[derive(Clone, Serialize)]
pub struct MemoryReportSourceView {
    pub status: String,
    #[serde(serialize_with = "serialize_optional_source_text")]
    pub text: Option<Arc<str>>,
}
fn serialize_optional_source_text<S: Serializer>(
    text: &Option<Arc<str>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    text.as_deref().serialize(serializer)
}
struct MemoryReportSource {
    context: ContextRef,
    generation: u64,
    withdrawal: u64,
    entry_id: i64,
    entry_revision: u64,
    digest: String,
    plan_id: Option<String>,
    view: MemoryReportSourceView,
}

enum Operation {
    MemorySourceCatalog(ReportCatalogBuffer),
    MemorySourceRead(ReportBuffer),
    PrepareNode {
        request_id: String,
        plan_id: String,
        node_id: String,
        evidence_digest: String,
    },
    Catalog,
    SealReport(String),
    PreviewReportRetention {
        plan_id: String,
        retirement_digest: String,
    },
    RetireRetainingReport(String),
    ListReports(ReportCatalogBuffer),
    ReadReport {
        plan_id: String,
        buffer: ReportBuffer,
    },
    PreviewReportRelease {
        plan_id: String,
        report_digest: String,
    },
    ReleaseReport(String),
    ReportRecovery {
        request_id: String,
        action: PlanReportRecoveryAction,
        plan_id: Option<String>,
        report_digest: Option<String>,
    },
    Create,
    ProposeRepair(String),
    Review(String),
    ReviewReportProcedure(String),
    Bind(BindIntent),
    Approve(Binding),
    Export {
        plan_id: String,
        receiver: ContextRef,
    },
    Claim(String),
    Recovery {
        request_id: String,
        action: PlanRecoveryAction,
        plan_id: Option<String>,
    },
    Retire(String),
}

impl Operation {
    fn is_memory_source(&self) -> bool {
        matches!(
            self,
            Self::MemorySourceCatalog(_) | Self::MemorySourceRead(_)
        )
    }
    fn is_report(&self) -> bool {
        matches!(
            self,
            Self::ListReports(_) | Self::ReadReport { .. } | Self::ReportRecovery { .. }
        ) || self.is_report_release()
    }

    fn is_report_release(&self) -> bool {
        matches!(
            self,
            Self::PreviewReportRelease { .. } | Self::ReleaseReport(_)
        )
    }

    fn is_retention(&self) -> bool {
        matches!(
            self,
            Self::SealReport(_)
                | Self::PreviewReportRetention { .. }
                | Self::RetireRetainingReport(_)
        )
    }
}

struct Pending {
    operation: Operation,
    context: ContextRef,
    deadline: Instant,
}

#[derive(Default)]
pub struct PlanWorkCard {
    catalog: Vec<PlanCatalogEntry>,
    loaded: bool,
    pending: Option<Pending>,
    controller: PlanController,
    prepared_goal_review_scope: Option<(ContextRef, u64, u64)>,
    repair_review_scope: Option<(ContextRef, u64, u64)>,
    selection: PlanSelectionController,
    status: String,
    saved_plan: Option<String>,
    binding: Option<Binding>,
    prepared_binding: Option<PreparedBinding>,
    transfer: Option<TransferCode>,
    recovery_offer: Option<ScopedRecoveryOffer>,
    report_scope: Option<(ContextRef, u64)>,
    retained_reports: RetainedReportsView,
    retained_catalog_digest: Option<String>,
    opened_report: Option<OpenedReport>,
    memory_report_source: Option<MemoryReportSource>,
    memory_report_source_revision: u64,
    prepared_retention: Option<PreparedRetention>,
}

struct OpenedReport {
    context: ContextRef,
    generation: u64,
    withdrawal: u64,
    plan_id: String,
    digest: String,
}

impl PlanWorkCard {
    pub fn enabled(host: &SharedHost) -> bool {
        host.gate.admits_work_card()
            && host.gate.proposals_supported()
            && host.gate.delegation_supported()
    }

    fn reports_enabled(host: &SharedHost) -> bool {
        Self::enabled(host) && host.gate.retained_plan_reports_supported()
    }

    fn sync_report_scope(&mut self, host: &SharedHost, context: Option<&ContextRef>) {
        let scope = context
            .filter(|context| Self::reports_enabled(host) && context.project_id.is_some())
            .map(|context| (context.clone(), host.gate.connection_generation()));
        if self.report_scope != scope {
            self.report_scope = scope;
            self.opened_report = None;
            if self.memory_report_source.take().is_some() {
                self.memory_report_source_revision =
                    self.memory_report_source_revision.wrapping_add(1);
            }
            self.retained_reports = RetainedReportsView::default();
            self.retained_catalog_digest = None;
            self.prepared_retention = None;
            if self.pending.as_ref().is_some_and(|pending| {
                pending.operation.is_report()
                    || pending.operation.is_memory_source()
                    || pending.operation.is_retention()
                    || matches!(pending.operation, Operation::ReviewReportProcedure(_))
            }) {
                self.pending = None;
            }
        }
    }

    pub fn memory_report_source_revision(&self) -> u64 {
        self.memory_report_source_revision
    }

    pub fn can_open_memory_report_source(
        &self,
        host: &SharedHost,
        context: &ContextRef,
        row: &crate::MemoryManagementEntry,
    ) -> bool {
        Self::reports_enabled(host)
            && host.gate.plan_report_release_supported()
            && context.host_id == host.gate.host_id()
            && crate::valid_context(context)
            && crate::work_card::memory_report_source_digest(row).is_some()
            && matches!(&row.entry.scope, crate::MemoryScope::Project(project) if Some(project) == context.project_id.as_ref())
    }
    pub fn open_memory_report_source(
        &mut self,
        host: &mut SharedHost,
        context: &ContextRef,
        row: &crate::MemoryManagementEntry,
        now: Instant,
    ) -> Result<(), String> {
        if !self.can_open_memory_report_source(host, context, row) {
            return Err("Retained report sources are unavailable in this pane.".into());
        }
        self.sync_report_scope(host, Some(context));
        if self.pending.is_some() {
            return Err("Wait for the current plan request to finish.".into());
        }
        let digest = crate::work_card::memory_report_source_digest(row)
            .ok_or("This memory has no reviewed report source.")?;
        let buffer = ReportCatalogBuffer::new(context.clone());
        self.memory_report_source = Some(MemoryReportSource {
            context: context.clone(),
            generation: host.gate.connection_generation(),
            withdrawal: host.work_card_withdrawal_generation(),
            entry_id: row.entry.id,
            entry_revision: row.entry.revision,
            digest: digest.into(),
            plan_id: None,
            view: MemoryReportSourceView {
                status: "Finding an accessible report source…".into(),
                text: None,
            },
        });
        self.memory_report_source_revision = self.memory_report_source_revision.wrapping_add(1);
        host.send(buffer.request());
        self.pending = Some(Pending {
            operation: Operation::MemorySourceCatalog(buffer),
            context: context.clone(),
            deadline: now + RESPONSE_TIMEOUT,
        });
        Ok(())
    }
    pub fn memory_report_source_view(
        &self,
        host: &SharedHost,
        context: &ContextRef,
        row: &crate::MemoryManagementEntry,
    ) -> Option<&MemoryReportSourceView> {
        let source = self.memory_report_source.as_ref()?;
        (self.memory_source_current(host,Some(context)) && source.entry_id == row.entry.id && source.entry_revision == row.entry.revision
            && crate::work_card::memory_report_source_digest(row) == Some(source.digest.as_str())
            && matches!(&row.entry.scope, crate::MemoryScope::Project(project) if Some(project) == context.project_id.as_ref()))
            .then_some(&source.view)
    }
    fn memory_source_current(&self, host: &SharedHost, context: Option<&ContextRef>) -> bool {
        self.memory_report_source.as_ref().is_some_and(|source| {
            Self::reports_enabled(host)
                && host.gate.plan_report_release_supported()
                && context == Some(&source.context)
                && source.generation == host.gate.connection_generation()
                && source.withdrawal == host.work_card_withdrawal_generation()
        })
    }
    fn memory_source_error(&mut self, status: &str) {
        if let Some(source) = self.memory_report_source.as_mut() {
            source.view.status = status.into();
            source.view.text = None;
            self.memory_report_source_revision = self.memory_report_source_revision.wrapping_add(1);
        }
    }
    fn observe_memory_source(&mut self, host: &mut SharedHost, pending: Pending, reply: Reply) {
        if !self.memory_source_current(host, Some(&pending.context)) {
            if self.memory_report_source.take().is_some() {
                self.memory_report_source_revision =
                    self.memory_report_source_revision.wrapping_add(1);
            }
            return;
        }
        let (operation, request) = match pending.operation {
            Operation::MemorySourceCatalog(mut buffer) => match buffer.page(reply) {
                Ok(false) => {
                    let request = buffer.request();
                    (Operation::MemorySourceCatalog(buffer), request)
                }
                Ok(true) => {
                    let catalog = buffer.into_catalog().expect("complete source catalog");
                    let source = self.memory_report_source.as_mut().expect("current source");
                    let mut matches = catalog
                        .reports
                        .iter()
                        .filter(|entry| entry.available && entry.report_digest == source.digest);
                    let Some(entry) = matches.next() else {
                        self.memory_source_error(
                            "The report source is not accessible in this pane.",
                        );
                        return;
                    };
                    if matches.next().is_some() {
                        self.memory_source_error("The report source is ambiguous in this pane.");
                        return;
                    }
                    source.plan_id = Some(entry.plan_id.clone());
                    source.view.status = "Reading the verified report source…".into();
                    self.memory_report_source_revision =
                        self.memory_report_source_revision.wrapping_add(1);
                    let buffer = ReportBuffer::new(
                        entry.plan_id.clone(),
                        pending.context.clone(),
                        Some(source.digest.clone()),
                    );
                    let request = buffer.request();
                    (Operation::MemorySourceRead(buffer), request)
                }
                Err(_) => {
                    self.memory_source_error("Eva could not verify the accessible report catalog. Open the source again.");
                    return;
                }
            },
            Operation::MemorySourceRead(mut buffer) => match buffer.page(reply) {
                Ok(false) => {
                    let request = buffer.request();
                    (Operation::MemorySourceRead(buffer), request)
                }
                Ok(true) => {
                    let value: serde_json::Value =
                        serde_json::from_slice(buffer.bytes().expect("verified source bytes"))
                            .expect("verified source JSON");
                    let source = self.memory_report_source.as_mut().expect("current source");
                    source.view.text =
                        Some(Arc::from(companion_client::terminal_safe_json(&value)));
                    source.view.status = "Verified report source · read-only".into();
                    self.memory_report_source_revision =
                        self.memory_report_source_revision.wrapping_add(1);
                    return;
                }
                Err(_) => {
                    self.memory_source_error(
                        "Eva could not verify this report source. Open the source again.",
                    );
                    return;
                }
            },
            _ => unreachable!("source operation"),
        };
        host.send(request);
        self.pending = Some(Pending {
            operation,
            context: pending.context,
            deadline: pending.deadline,
        });
    }

    fn procedure_digest(
        &self,
        host: &SharedHost,
        context: &ContextRef,
        plan_id: &str,
    ) -> Option<&str> {
        let OpenedReport {
            context: scope,
            generation,
            withdrawal,
            plan_id: opened_id,
            digest,
        } = self.opened_report.as_ref()?;
        (Self::reports_enabled(host)
            && host.gate.plan_report_procedure_supported()
            && scope == context
            && *generation == host.gate.connection_generation()
            && *withdrawal == host.work_card_withdrawal_generation()
            && opened_id == plan_id
            && self
                .retained_reports
                .report
                .as_ref()
                .is_some_and(|report| report.plan_id == plan_id)
            && self.retained_reports.rows.iter().any(|entry| {
                entry.plan_id == plan_id && entry.available && entry.report_digest == *digest
            }))
        .then_some(digest.as_str())
    }

    fn report_review(
        &self,
        context: &ContextRef,
    ) -> Option<&companion_client::plans::ReviewedPlan> {
        self.controller
            .reviewed()
            .filter(|review| review.context() == context)
    }

    fn valid_retention_approval(
        &self,
        host: &SharedHost,
        context: &ContextRef,
    ) -> Option<&PreparedRetention> {
        let review = self.report_review(context)?;
        self.prepared_retention.as_ref().filter(|prepared| {
            prepared.context == *context
                && prepared.generation == host.gate.connection_generation()
                && prepared.plan_id == review.plan_id()
                && Some(prepared.retirement_digest.as_str()) == review.retirement_digest()
        })
    }

    fn prepared_binding_current(&self, host: &SharedHost, context: &ContextRef) -> bool {
        let Some(prepared) = self.prepared_binding.as_ref() else {
            return false;
        };
        host.gate.plan_node_preparation_supported()
            && host.gate.admits_work_card()
            && prepared.withdrawal_generation == host.work_card_withdrawal_generation()
            && prepared.context == *context
            && prepared.generation == host.gate.connection_generation()
            && self
                .binding
                .as_ref()
                .is_some_and(|b| b.selection_id == prepared.selection_id)
            && self.controller.reviewed().is_some_and(|r| {
                r.context() == context && r.evidence_digest() == prepared.evidence_digest
            })
    }

    pub fn view(&self, host: &SharedHost, context: &ContextRef) -> Option<View> {
        let project_id = context.project_id.clone()?;
        if !Self::enabled(host) {
            return None;
        }
        let review = self
            .controller
            .reviewed()
            .filter(|review| review.context() == context)
            .map(|review| Review {
                plan_id: review.plan_id().into(),
                graph: review.graph().clone(),
                nodes: review.nodes().to_vec(),
                prepared_goal_checks: if self.prepared_goal_review_scope.as_ref().is_some_and(
                    |(scope, generation, withdrawal)| {
                        scope == context
                            && *generation == host.gate.connection_generation()
                            && *withdrawal == host.work_card_withdrawal_generation()
                    },
                ) && host.gate.plan_prepared_goal_evidence_supported()
                {
                    review.prepared_goal_checks().to_vec()
                } else {
                    Vec::new()
                },
                repair_failures: if host.gate.plan_repair_evidence_supported() {
                    Some(
                        if self.repair_review_scope.as_ref().is_some_and(
                            |(scope, generation, withdrawal)| {
                                scope == context
                                    && *generation == host.gate.connection_generation()
                                    && *withdrawal == host.work_card_withdrawal_generation()
                                    && host.gate.admits_work_card()
                            },
                        ) {
                            review.repair_failures().unwrap_or_default().to_vec()
                        } else {
                            Vec::new()
                        },
                    )
                } else {
                    None
                },
                retirement_digest: review.retirement_digest().map(str::to_owned),
            });
        Some(View {
            project_id,
            rows: self.catalog.clone(),
            loaded: self.loaded,
            pending: self.pending.is_some(),
            repair_supported: host.gate.plan_repair_supported(),
            preparation_supported: host.gate.plan_node_preparation_supported(),
            status: self.status.clone(),
            saved_plan: self.saved_plan.clone(),
            review,
            proposals: host
                .proposals
                .proposals()
                .filter(|proposal| &proposal.context == context)
                .filter(|proposal| bind_dropdown_id(&proposal.proposal_id))
                .filter_map(|proposal| {
                    let ProposalChange::AgentTask { title, .. } = &proposal.change else {
                        return None;
                    };
                    Some(Proposal {
                        proposal_id: proposal.proposal_id.clone(),
                        digest: proposal.digest.clone(),
                        title: title.clone(),
                        text: crate::proposal::card_text(proposal),
                    })
                })
                .collect(),
            binding: self
                .binding
                .as_ref()
                .filter(|b| !b.prepared || self.prepared_binding_current(host, context))
                .cloned(),
            receiver_address: serde_json::to_string(context).expect("context address"),
            transfer: self.transfer.clone(),
            plan_recovery: host
                .gate
                .plan_recovery_supported()
                .then(|| PlanRecoveryView {
                    offer: self
                        .recovery_offer
                        .as_ref()
                        .filter(|offer| {
                            offer.context == *context
                                && offer.generation == host.gate.connection_generation()
                        })
                        .map(|saved| saved.offer.clone()),
                }),
            retained_reports: Self::reports_enabled(host).then(|| {
                let mut reports =
                    if self
                        .report_scope
                        .as_ref()
                        .is_some_and(|(owner, generation)| {
                            owner == context && *generation == host.gate.connection_generation()
                        })
                    {
                        self.retained_reports.clone()
                    } else {
                        RetainedReportsView::default()
                    };
                if let Some(report) = reports.report.as_mut() {
                    report.procedure_digest = self
                        .procedure_digest(host, context, &report.plan_id)
                        .map(str::to_owned);
                }
                reports.release_supported = host.gate.plan_report_release_supported();
                if !reports.release_supported {
                    reports.release_approval = None;
                }
                reports.recovery_supported = host.gate.plan_report_recovery_supported();
                if !reports.recovery_supported {
                    reports.recovery_offer = None;
                }
                reports
            }),
            report_retention: self
                .report_review(context)
                .filter(|_| host.gate.plan_report_retention_supported())
                .map(|review| {
                    let complete = review.nodes().iter().all(|node| node.state == "completed");
                    ReportRetentionView {
                        plan_id: review.plan_id().into(),
                        can_seal: complete,
                        can_preview: complete && review.retirement_digest().is_some(),
                        approval: self
                            .valid_retention_approval(host, context)
                            .map(|value| value.approval.clone()),
                    }
                }),
        })
    }

    pub fn manages_proposal(&self, id: &str) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|binding| binding.proposal_id == id)
            || self
                .pending
                .as_ref()
                .is_some_and(|pending| match &pending.operation {
                    Operation::Bind(intent) => intent.proposal_id == id,
                    Operation::Approve(binding) => binding.proposal_id == id,
                    _ => false,
                })
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|pending| pending.deadline)
            .into_iter()
            .chain(self.transfer.as_ref().map(|transfer| transfer.expires))
            .min()
    }

    pub fn begin(
        &mut self,
        host: &mut SharedHost,
        context: ContextRef,
        action: Action,
    ) -> Result<(), String> {
        self.sync_report_scope(host, Some(&context));
        if !Self::enabled(host) || context.project_id.is_none() {
            return Err("Choose a Workspace project connected to Eva.".into());
        }
        if self.pending.is_some() {
            return Err("Wait for the current plan request to finish.".into());
        }
        let (request, operation, message) = match action {
            Action::PrepareNode { plan_id, node_id } => {
                if !host.gate.plan_node_preparation_supported() {
                    return Err("Task draft preparation is unavailable on this connection.".into());
                }
                if self.binding.is_some() && self.prepared_binding.is_none() {
                    return Err("Resolve the current reviewed task draft first.".into());
                }
                let review = self
                    .controller
                    .reviewed()
                    .filter(|r| r.context() == &context && r.plan_id() == plan_id)
                    .ok_or("Review this plan before preparing a task draft.")?;
                if !review
                    .nodes()
                    .iter()
                    .any(|n| n.node_id == node_id && n.state == "ready")
                {
                    return Err("Choose a ready node from the current review.".into());
                }
                let request_id = format!("prepare-{}", uuid::Uuid::new_v4());
                let evidence_digest = review.evidence_digest().to_owned();
                (
                    Request::PlanPrepareNode {
                        request_id: request_id.clone(),
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                        node_id: node_id.clone(),
                        evidence_digest: evidence_digest.clone(),
                    },
                    Operation::PrepareNode {
                        request_id,
                        plan_id,
                        node_id,
                        evidence_digest,
                    },
                    "Preparing the selected node's task draft for review…",
                )
            }
            Action::SealReport { plan_id } => {
                let review = self
                    .report_review(&context)
                    .filter(|review| {
                        host.gate.plan_report_retention_supported()
                            && review.plan_id() == plan_id
                            && review.nodes().iter().all(|node| node.state == "completed")
                    })
                    .ok_or("Review the completed plan in this pane before sealing its report.")?;
                let evidence_digest = review.evidence_digest().to_owned();
                self.prepared_retention = None;
                (
                    Request::PlanReportSeal {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                        evidence_digest,
                    },
                    Operation::SealReport(plan_id),
                    "Sealing the reviewed report…",
                )
            }
            Action::PreviewReportRetention { plan_id } => {
                let retirement_digest = self
                    .report_review(&context)
                    .filter(|review| {
                        host.gate.plan_report_retention_supported()
                            && review.plan_id() == plan_id
                            && review.nodes().iter().all(|node| node.state == "completed")
                    })
                    .and_then(|review| review.retirement_digest())
                    .ok_or("Review the completed plan and its retirement evidence in this pane.")?
                    .to_owned();
                self.prepared_retention = None;
                (
                    Request::PlanReportRetentionPreview {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                    },
                    Operation::PreviewReportRetention {
                        plan_id,
                        retirement_digest,
                    },
                    "Reviewing report retention…",
                )
            }
            Action::RetireRetainingReport {
                plan_id,
                retention_digest,
            } => {
                if self
                    .binding
                    .as_ref()
                    .is_some_and(|binding| binding.plan_id == plan_id)
                {
                    return Err("Resolve the bound suggestion before retiring this plan.".into());
                }
                if !host.gate.plan_report_retention_supported()
                    || !self
                        .valid_retention_approval(host, &context)
                        .is_some_and(|prepared| {
                            prepared.plan_id == plan_id
                                && prepared.approval.retention_digest == retention_digest
                        })
                {
                    return Err("Review report retention again before retiring the plan.".into());
                }
                self.prepared_retention = None;
                (
                    Request::PlanRetireRetainingReport {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                        retention_digest,
                    },
                    Operation::RetireRetainingReport(plan_id),
                    "Retiring the plan and retaining its report…",
                )
            }
            Action::ListReports => {
                if !Self::reports_enabled(host) {
                    return Err("This connection cannot browse retained reports.".into());
                }
                self.retained_reports = RetainedReportsView::default();
                self.retained_catalog_digest = None;
                let buffer = ReportCatalogBuffer::new(context.clone());
                (
                    buffer.request(),
                    Operation::ListReports(buffer),
                    "Loading retained reports…",
                )
            }
            Action::ReviewReportProcedure {
                plan_id,
                report_digest,
            } => {
                if self.procedure_digest(host, &context, &plan_id) != Some(report_digest.as_str()) {
                    return Err("Open the current verified report in this pane before reviewing its procedure.".into());
                }
                (
                    Request::PlanReportProcedureReview {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                        report_digest,
                    },
                    Operation::ReviewReportProcedure(plan_id),
                    "Preparing the report procedure for separate review…",
                )
            }
            Action::ReadReport { plan_id } => {
                if !Self::reports_enabled(host) {
                    return Err("This connection cannot browse retained reports.".into());
                }
                let entry = self
                    .retained_reports
                    .rows
                    .iter()
                    .find(|entry| entry.plan_id == plan_id && entry.available)
                    .ok_or("Select an available report from this project's catalog.")?;
                let buffer = ReportBuffer::new(
                    plan_id.clone(),
                    context.clone(),
                    Some(entry.report_digest.clone()),
                );
                self.retained_reports.report = None;
                self.opened_report = None;
                (
                    buffer.request(),
                    Operation::ReadReport { plan_id, buffer },
                    "Reading the sealed report…",
                )
            }
            Action::PreviewReportRelease { plan_id } => {
                if !host.gate.plan_report_release_supported() {
                    return Err("This connection cannot release retained report access.".into());
                }
                let entry = self
                    .retained_reports
                    .rows
                    .iter()
                    .find(|entry| entry.plan_id == plan_id)
                    .ok_or("Select a report from this pane's retained catalog.")?;
                let report_digest = entry.report_digest.clone();
                self.retained_reports.release_approval = None;
                (
                    Request::PlanReportReleasePreview {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                    },
                    Operation::PreviewReportRelease {
                        plan_id,
                        report_digest,
                    },
                    "Reviewing release of report access…",
                )
            }
            Action::ReleaseReport {
                plan_id,
                release_digest,
            } => {
                if !host.gate.plan_report_release_supported()
                    || !self
                        .retained_reports
                        .release_approval
                        .as_ref()
                        .is_some_and(|approval| {
                            approval.plan_id == plan_id && approval.release_digest == release_digest
                        })
                {
                    return Err("Review the current report access before releasing it.".into());
                }
                self.retained_reports.release_approval = None;
                (
                    Request::PlanReportRelease {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                        release_digest,
                    },
                    Operation::ReleaseReport(plan_id),
                    "Releasing report access…",
                )
            }
            Action::ExportReportRecovery { ref plan_id }
            | Action::CancelReportRecovery { ref plan_id } => {
                if !host.gate.plan_report_recovery_supported() {
                    return Err("This connection does not support report access recovery.".into());
                }
                let cancel = matches!(action, Action::CancelReportRecovery { .. });
                let plan_id = plan_id.clone();
                let entry = self
                    .retained_reports
                    .rows
                    .iter()
                    .find(|entry| entry.plan_id == plan_id)
                    .ok_or("Select a report from this pane's retained catalog.")?;
                let report_digest = entry.report_digest.clone();
                let catalog_digest = self
                    .retained_catalog_digest
                    .clone()
                    .ok_or("Load the current retained reports before reviewing report recovery.")?;
                self.retained_reports.release_approval = None;
                self.retained_reports.recovery_offer = None;
                let request_id = recovery_request_id();
                let (request, action, message) = if cancel {
                    (
                        Request::PlanReportRecoveryCancel {
                            request_id: request_id.clone(),
                            context: context.clone(),
                            plan_id: plan_id.clone(),
                            report_digest: report_digest.clone(),
                            catalog_digest,
                        },
                        PlanReportRecoveryAction::Cancel,
                        "Cancelling the report recovery code…",
                    )
                } else {
                    (
                        Request::PlanReportRecoveryExport {
                            request_id: request_id.clone(),
                            context: context.clone(),
                            plan_id: plan_id.clone(),
                            report_digest: report_digest.clone(),
                            catalog_digest,
                        },
                        PlanReportRecoveryAction::Export,
                        "Creating a report recovery code…",
                    )
                };
                (
                    request,
                    Operation::ReportRecovery {
                        request_id,
                        action,
                        plan_id: Some(plan_id),
                        report_digest: Some(report_digest),
                    },
                    message,
                )
            }
            Action::ClaimReportRecovery { code } => {
                if !host.gate.plan_report_recovery_supported() {
                    return Err("This connection does not support report access recovery.".into());
                }
                let code = code.trim().to_owned();
                if !crate::valid_transfer_code(&code) {
                    return Err("Enter the saved report recovery code for this project.".into());
                }
                let request_id = recovery_request_id();
                (
                    Request::PlanReportRecoveryClaim {
                        request_id: request_id.clone(),
                        context: context.clone(),
                        code,
                    },
                    Operation::ReportRecovery {
                        request_id,
                        action: PlanReportRecoveryAction::Claim,
                        plan_id: None,
                        report_digest: None,
                    },
                    "Recovering report access…",
                )
            }
            Action::Catalog => {
                self.prepared_retention = None;
                self.catalog.clear();
                self.loaded = false;
                self.controller = PlanController::default();
                (
                    PlanController::catalog_request(context.clone())
                        .map_err(|error| error.to_string())?,
                    Operation::Catalog,
                    "Loading project plans…",
                )
            }
            Action::Create { tasks } => {
                if !self.loaded {
                    return Err("Load the current project plans before saving.".into());
                }
                if tasks.is_empty() || tasks.len() > MAX_TASKS {
                    return Err("Enter between 1 and 32 plan tasks.".into());
                }
                let plan_json =
                    serde_json::json!({"schema_version": 1, "tasks": tasks}).to_string();
                if plan_json.len() > MAX_GRAPH_BYTES {
                    return Err("Keep the plan within 16 KiB.".into());
                }
                self.controller = PlanController::default();
                (
                    Request::PlanCreate {
                        context: context.clone(),
                        plan_json,
                    },
                    Operation::Create,
                    "Saving the authored plan…",
                )
            }
            Action::Review { plan_id } => {
                self.repair_review_scope = host.gate.plan_repair_evidence_supported().then(|| {
                    (
                        context.clone(),
                        host.gate.connection_generation(),
                        host.work_card_withdrawal_generation(),
                    )
                });
                self.controller
                    .set_repair_evidence_enabled(host.gate.plan_repair_evidence_supported());
                self.prepared_goal_review_scope =
                    host.gate.plan_prepared_goal_evidence_supported().then(|| {
                        (
                            context.clone(),
                            host.gate.connection_generation(),
                            host.work_card_withdrawal_generation(),
                        )
                    });
                self.controller.set_prepared_goal_evidence_enabled(
                    host.gate.plan_prepared_goal_evidence_supported(),
                );
                self.prepared_retention = None;
                if self.prepared_binding.take().is_some() {
                    self.binding = None;
                }
                if !self.catalog.iter().any(|row| row.plan_id == plan_id) {
                    return Err("Load the selected plan from this project again.".into());
                }
                (
                    self.controller
                        .begin_review(plan_id.clone(), context.clone())
                        .map_err(|error| error.to_string())?,
                    Operation::Review(plan_id),
                    "Reading the plan and execution evidence…",
                )
            }
            Action::ProposeRepair { plan_id, node_id } => {
                if host.gate.plan_repair_evidence_supported()
                    != self
                        .controller
                        .reviewed()
                        .is_some_and(|review| review.repair_failures().is_some())
                {
                    return Err(
                        "Repair evidence capability changed. Review this plan again.".into(),
                    );
                }
                if !host.gate.plan_repair_supported() {
                    return Err("This coordinator has not negotiated plan repair proposals.".into());
                }
                (
                    repair_request(&self.controller, &context, plan_id.clone(), node_id)?,
                    Operation::ProposeRepair(plan_id),
                    "Preparing a repair suggestion from the reviewed verification…",
                )
            }
            Action::Bind {
                plan_id,
                node_id,
                proposal_id,
                proposal_digest,
            } => {
                if self.binding.is_some() {
                    return Err("Finish reviewing the current bound suggestion first.".into());
                }
                let review = self
                    .controller
                    .reviewed()
                    .filter(|review| review.plan_id() == plan_id && review.context() == &context)
                    .ok_or(
                        "Review a ready node in the current plan before binding a suggestion.",
                    )?;
                let proposal = exact_proposal(host, &context, &proposal_id, &proposal_digest)
                    .ok_or("Review a current Eva task suggestion before binding it.")?;
                let request = self
                    .selection
                    .begin_selection(uuid::Uuid::new_v4().to_string(), review, &node_id, proposal)
                    .map_err(|error| error.to_string())?;
                let intent = BindIntent {
                    plan_id,
                    node_id,
                    proposal_id,
                    proposal_digest,
                    text: crate::proposal::card_text(proposal),
                };
                (
                    request,
                    Operation::Bind(intent),
                    "Binding the reviewed suggestion…",
                )
            }
            Action::Approve { selection_id } => {
                let binding = self
                    .binding
                    .as_ref()
                    .filter(|binding| {
                        binding.selection_id == selection_id
                            && self.controller.reviewed().is_some_and(|review| {
                                review.plan_id() == binding.plan_id && review.context() == &context
                            })
                    })
                    .ok_or("Review the exact bound plan suggestion before approving it.")?
                    .clone();
                let request = if self.prepared_binding_current(host, &context) {
                    Request::PlanApproveSelected {
                        context: context.clone(),
                        selection_id: binding.selection_id.clone(),
                    }
                } else {
                    let proposal = exact_proposal(
                        host,
                        &context,
                        &binding.proposal_id,
                        &binding.proposal_digest,
                    )
                    .ok_or("The bound suggestion is no longer available.")?;
                    self.selection
                        .approve_selected(&context, proposal)
                        .map_err(|error| error.to_string())?
                };
                self.prepared_binding = None;
                self.binding = None;
                (
                    request,
                    Operation::Approve(binding),
                    "Requesting the reviewed task draft…",
                )
            }
            Action::Export {
                plan_id,
                receiver_address,
            } => {
                let review = self
                    .controller
                    .reviewed()
                    .filter(|review| review.plan_id() == plan_id && review.context() == &context)
                    .ok_or("Review this plan before creating a transfer code.")?;
                if receiver_address.len() > 2048 {
                    return Err("Enter the address shown by the receiving pane.".into());
                }
                let receiver = serde_json::from_str::<ContextRef>(receiver_address.trim())
                    .ok()
                    .filter(|receiver| {
                        crate::valid_context(receiver)
                            && receiver.project_id == context.project_id
                            && (receiver.host_id != context.host_id
                                || receiver.pane_id != context.pane_id)
                    })
                    .ok_or("Enter an address for another connected pane in this project.")?;
                self.transfer = None;
                (
                    Request::PlanTransferExport {
                        context: context.clone(),
                        plan_id: plan_id.clone(),
                        evidence_digest: review.evidence_digest().into(),
                        receiver: receiver.clone(),
                    },
                    Operation::Export { plan_id, receiver },
                    "Creating the transfer code…",
                )
            }
            Action::Claim { code } => {
                let code = code.trim().to_owned();
                if !crate::valid_transfer_code(&code) {
                    return Err("Enter the plan transfer code from the controlling pane.".into());
                }
                (
                    Request::PlanTransferClaim {
                        context: context.clone(),
                        code: code.clone(),
                    },
                    Operation::Claim(code),
                    "Claiming the plan…",
                )
            }
            Action::ExportRecovery { ref plan_id } | Action::CancelRecovery { ref plan_id } => {
                if !host.gate.plan_recovery_supported() {
                    return Err("This connection does not support plan recovery codes.".into());
                }
                let cancel = matches!(action, Action::CancelRecovery { .. });
                let plan_id = plan_id.clone();
                let evidence_digest = self
                    .controller
                    .reviewed()
                    .filter(|review| review.plan_id() == plan_id && review.context() == &context)
                    .ok_or("Review the plan in this pane first.")?
                    .evidence_digest()
                    .to_owned();
                self.recovery_offer = None;
                let request_id = recovery_request_id();
                let (request, action, message) = if cancel {
                    (
                        Request::PlanRecoveryCancel {
                            context: context.clone(),
                            plan_id: plan_id.clone(),
                            evidence_digest,
                            request_id: request_id.clone(),
                        },
                        PlanRecoveryAction::Cancel,
                        "Cancelling the recovery code…",
                    )
                } else {
                    (
                        Request::PlanRecoveryExport {
                            context: context.clone(),
                            plan_id: plan_id.clone(),
                            evidence_digest,
                            request_id: request_id.clone(),
                        },
                        PlanRecoveryAction::Export,
                        "Creating a recovery code…",
                    )
                };
                (
                    request,
                    Operation::Recovery {
                        request_id,
                        action,
                        plan_id: Some(plan_id),
                    },
                    message,
                )
            }
            Action::ClaimRecovery { code } => {
                if !host.gate.plan_recovery_supported() {
                    return Err("This connection does not support plan recovery codes.".into());
                }
                let code = code.trim().to_owned();
                if !crate::valid_transfer_code(&code) {
                    return Err("Enter the saved recovery code for this project.".into());
                }
                let request_id = recovery_request_id();
                (
                    Request::PlanRecoveryClaim {
                        context: context.clone(),
                        code,
                        request_id: request_id.clone(),
                    },
                    Operation::Recovery {
                        request_id,
                        action: PlanRecoveryAction::Claim,
                        plan_id: None,
                    },
                    "Recovering plan control…",
                )
            }
            Action::Retire { plan_id, digest } => {
                if self
                    .binding
                    .as_ref()
                    .is_some_and(|binding| binding.plan_id == plan_id)
                {
                    return Err("Resolve the bound suggestion before retiring this plan.".into());
                }
                if !self.controller.reviewed().is_some_and(|review| {
                    review.plan_id() == plan_id && review.context() == &context
                }) {
                    return Err("Review this plan in the current project first.".into());
                }
                self.prepared_retention = None;
                (
                    self.controller
                        .confirm_retirement(&digest)
                        .map_err(|error| error.to_string())?,
                    Operation::Retire(plan_id),
                    "Retiring the reviewed plan…",
                )
            }
        };
        if operation.is_report() {
            self.retained_reports.status = message.into();
        } else {
            self.status = message.into();
        }
        self.queue(host, context, request, operation);
        Ok(())
    }

    fn queue(
        &mut self,
        host: &mut SharedHost,
        context: ContextRef,
        request: Request,
        operation: Operation,
    ) {
        host.send(request);
        self.pending = Some(Pending {
            operation,
            context,
            deadline: Instant::now() + RESPONSE_TIMEOUT,
        });
    }

    pub fn drain(&mut self, host: &mut SharedHost, context: Option<&ContextRef>, now: Instant) {
        self.sync_report_scope(host, context);
        if self.memory_report_source.is_some() && !self.memory_source_current(host, context) {
            if self.memory_report_source.take().is_some() {
                self.memory_report_source_revision =
                    self.memory_report_source_revision.wrapping_add(1);
            }
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.operation.is_memory_source())
            {
                self.pending = None;
            }
        }
        if self.opened_report.as_ref().is_some_and(
            |OpenedReport {
                 context: scope,
                 generation,
                 withdrawal,
                 ..
             }| {
                context != Some(scope)
                    || *generation != host.gate.connection_generation()
                    || *withdrawal != host.work_card_withdrawal_generation()
                    || !host.gate.plan_report_procedure_supported()
                    || !Self::reports_enabled(host)
            },
        ) {
            self.opened_report = None;
            if self.pending.as_ref().is_some_and(|pending| {
                matches!(pending.operation, Operation::ReviewReportProcedure(_))
            }) {
                self.pending = None;
            }
        }
        if self
            .repair_review_scope
            .as_ref()
            .is_some_and(|(scope, generation, withdrawal)| {
                context != Some(scope)
                    || *generation != host.gate.connection_generation()
                    || *withdrawal != host.work_card_withdrawal_generation()
                    || !host.gate.admits_work_card()
                    || !host.gate.plan_repair_evidence_supported()
            })
        {
            self.repair_review_scope = None;
            self.controller = PlanController::default();
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| matches!(pending.operation, Operation::Review(_)))
            {
                self.pending = None;
            }
        }
        if self.prepared_goal_review_scope.as_ref().is_some_and(
            |(scope, generation, withdrawal)| {
                context != Some(scope)
                    || *generation != host.gate.connection_generation()
                    || *withdrawal != host.work_card_withdrawal_generation()
                    || !host.gate.admits_work_card()
                    || !host.gate.plan_prepared_goal_evidence_supported()
            },
        ) {
            self.prepared_goal_review_scope = None;
            self.controller = PlanController::default();
            if self
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.operation, Operation::Review(_)))
            {
                self.pending = None;
            }
        }
        self.recovery_offer.take_if(|offer| {
            !host.gate.plan_recovery_supported()
                || context != Some(&offer.context)
                || offer.generation != host.gate.connection_generation()
        });
        if self
            .transfer
            .take_if(|offer| offer.expires <= now)
            .is_some()
            && self.status == "Plan transfer code created."
        {
            self.status = "The plan transfer code expired.".into();
        }
        if let Some(expired) = self.pending.take_if(|pending| pending.deadline <= now) {
            if expired.operation.is_memory_source() {
                self.memory_source_error(
                    "Eva did not finish opening the report source. Try opening it again.",
                );
            } else if expired.operation.is_report() {
                self.retained_reports.status = "Eva did not finish the report request.".into();
            } else {
                if expired.operation.is_retention() {
                    self.prepared_retention = None;
                }
                self.controller = PlanController::default();
                if matches!(
                    &expired.operation,
                    Operation::Bind(_) | Operation::Approve(_)
                ) {
                    self.selection.reset();
                }
                self.status = match expired.operation {
                    Operation::Create
                    | Operation::Retire(_)
                    | Operation::RetireRetainingReport(_)
                    | Operation::Approve(_)
                    | Operation::Claim(_)
                    | Operation::Recovery {
                        action: PlanRecoveryAction::Claim,
                        ..
                    } => {
                        self.loaded = false;
                        self.catalog.clear();
                        "Plan change unconfirmed. Reload the project plans before trying again."
                    }
                    _ => "Eva did not confirm the plan request. Reload or review the plan again.",
                }
                .into();
            }
        }
        while let Some(reply) = host.take_plan() {
            if let Reply::PlanNodePreparationResult { request_id, .. } = &reply {
                if let Some(pending)=self.pending.take_if(|p| Some(&p.context)==context && matches!(&p.operation, Operation::PrepareNode {request_id:r,..} if r==request_id)) {self.observe(host,pending,reply);}
                continue;
            }
            let report_request_id = match &reply {
                Reply::PlanReportRecoveryOffer { request_id, .. }
                | Reply::PlanReportRecoveryResult { request_id, .. } => Some(request_id),
                _ => None,
            };
            if let Some(request_id) = report_request_id {
                if let Some(pending) = self.pending.take_if(|pending| {
                    Some(&pending.context) == context && matches!(&pending.operation, Operation::ReportRecovery { request_id: expected, .. } if expected == request_id)
                }) {
                    self.observe_report_recovery(pending, reply);
                }
                continue;
            }
            let request_id = match &reply {
                Reply::PlanRecoveryOffer { request_id, .. }
                | Reply::PlanRecoveryResult { request_id, .. } => Some(request_id),
                _ => None,
            };
            if let Some(request_id) = request_id {
                if let Some(pending) = self.pending.take_if(|pending| {
                    Some(&pending.context) == context && matches!(&pending.operation, Operation::Recovery { request_id: expected, .. } if expected == request_id)
                }) {
                    self.observe_recovery(host, pending, reply);
                }
                continue;
            }
            if let Reply::RetainedPlanReportReleased {
                context: released_scope,
                plan_id,
                report_digest,
            } = &reply
            {
                if context == Some(released_scope) && host.gate.plan_report_release_supported() {
                    self.report_released(plan_id, Some(report_digest));
                }
                continue;
            }
            if let Reply::PlanControlTransferred {
                context: source,
                plan_id,
                ..
            } = &reply
            {
                if context == Some(source) {
                    self.control_transferred(host, plan_id);
                }
                continue;
            }
            if let Some(pending) = self.pending.take() {
                if Some(&pending.context) == context {
                    self.observe(host, pending, reply);
                }
            }
        }
        if self.binding.as_ref().is_some_and(|binding| {
            !context.is_some_and(|context| {
                self.prepared_binding_current(host, context)
                    || exact_proposal(
                        host,
                        context,
                        &binding.proposal_id,
                        &binding.proposal_digest,
                    )
                    .is_some()
            })
        }) {
            self.binding = None;
            self.prepared_binding = None;
            self.selection.reset();
        }
    }

    fn observe_recovery(&mut self, host: &mut SharedHost, pending: Pending, reply: Reply) {
        let Operation::Recovery {
            action,
            plan_id: expected_id,
            ..
        } = pending.operation
        else {
            return;
        };
        match reply {
            Reply::PlanRecoveryOffer {
                context,
                plan_id,
                code,
                ..
            } if action == PlanRecoveryAction::Export
                && Some(&plan_id) == expected_id.as_ref()
                && context == pending.context
                && crate::valid_transfer_code(&code) =>
            {
                self.recovery_offer = Some(ScopedRecoveryOffer {
                    offer: PlanRecoveryCode { plan_id, code },
                    context,
                    generation: host.gate.connection_generation(),
                });
                self.status = "Recovery code created. Save it before closing this pane.".into();
            }
            Reply::PlanRecoveryResult {
                context,
                plan_id,
                action: received_action,
                status,
                ..
            } if context == pending.context && received_action == action => {
                match (action, status.as_str(), plan_id) {
                    (PlanRecoveryAction::Claim, "plan_recovered", Some(id)) => {
                        self.saved_plan = Some(id);
                        self.after_change(host, context, "Plan control recovered in this pane.");
                    }
                    (PlanRecoveryAction::Cancel, "plan_recovery_cancelled", _) => {
                        self.status = "Recovery code cancelled.".into();
                    }
                    _ => self.status = outcome(&status).into(),
                }
            }
            _ => self.status = "Eva returned an unexpected plan recovery response.".into(),
        }
    }

    fn observe(&mut self, host: &mut SharedHost, pending: Pending, reply: Reply) {
        if pending.operation.is_memory_source() {
            self.observe_memory_source(host, pending, reply);
            return;
        }
        if matches!(pending.operation, Operation::ReportRecovery { .. }) {
            self.pending = Some(pending);
            return;
        }
        if pending.operation.is_report_release() {
            self.observe_report_release(pending, reply);
            return;
        }
        if pending.operation.is_report() {
            self.observe_report_page(host, pending, reply);
            return;
        }
        match (&pending.operation, reply) {
            (
                Operation::PrepareNode {
                    request_id: expected,
                    plan_id: id,
                    node_id: node,
                    evidence_digest: digest,
                },
                response @ Reply::PlanNodePreparationResult { .. },
            ) => {
                if !companion_protocol::valid_plan_node_preparation_result(&response) {
                    self.status = "Eva returned an invalid task draft.".into();
                    return;
                }
                let Reply::PlanNodePreparationResult {
                    request_id,
                    context,
                    plan_id,
                    node_id,
                    evidence_digest,
                    status,
                    prepared,
                } = response
                else {
                    unreachable!()
                };
                let current = self.controller.reviewed().is_some_and(|r| {
                    r.context() == &context
                        && r.plan_id() == id
                        && r.evidence_digest() == digest
                        && r.nodes()
                            .iter()
                            .any(|n| n.node_id == *node && n.state == "ready")
                });
                if request_id != *expected
                    || plan_id != *id
                    || node_id != *node
                    || evidence_digest != *digest
                    || context != pending.context
                    || !current
                {
                    self.status = "The reviewed node changed. Review the plan again.".into();
                    return;
                }
                if let Some(prepared) = prepared.filter(|_| status == "plan_node_prepared") {
                    self.prepared_binding = Some(PreparedBinding {
                        context,
                        generation: host.gate.connection_generation(),
                        withdrawal_generation: host.work_card_withdrawal_generation(),
                        evidence_digest,
                        selection_id: prepared.selection_id.clone(),
                    });
                    self.binding = Some(Binding {
                        selection_id: prepared.selection_id,
                        plan_id,
                        node_id,
                        proposal_id: prepared.proposal_id,
                        proposal_digest: String::new(),
                        text: format!("{}\n\n{}", prepared.title, prepared.goal),
                        prepared: true,
                    });
                    self.status =
                        "Task draft prepared. Review its goal, then approve separately.".into();
                } else {
                    self.status = outcome(&status).into();
                }
            }
            (
                Operation::SealReport(id),
                Reply::PlanReportChangeResult {
                    plan_id,
                    action: PlanReportAction::Seal,
                    status,
                    ..
                },
            ) if id == &plan_id => {
                self.status = if status == "plan_report_sealed" {
                    "Plan report sealed."
                } else {
                    outcome(&status)
                }
                .into();
            }
            (
                Operation::PreviewReportRetention {
                    plan_id: id,
                    retirement_digest: expected,
                },
                Reply::PlanReportRetentionReview {
                    plan_id,
                    context,
                    retirement_digest,
                    report_digest,
                    retention_digest,
                },
            ) if id == &plan_id && pending.context == context => {
                if expected == &retirement_digest
                    && report_digest_valid(&report_digest)
                    && report_digest_valid(&retention_digest)
                    && self.report_review(&context).is_some_and(|review| {
                        review.plan_id() == plan_id
                            && review.retirement_digest() == Some(retirement_digest.as_str())
                    })
                {
                    self.prepared_retention = Some(PreparedRetention {
                        context,
                        generation: host.gate.connection_generation(),
                        plan_id,
                        retirement_digest,
                        approval: ReportRetentionApproval {
                            report_digest,
                            retention_digest,
                        },
                    });
                    self.status.clear();
                } else {
                    self.status = "The retirement evidence changed. Review the plan again.".into();
                }
            }
            (
                Operation::PreviewReportRetention { plan_id: id, .. },
                Reply::PlanReportChangeResult {
                    plan_id,
                    action: PlanReportAction::PreviewRetention,
                    status,
                    ..
                },
            ) if id == &plan_id => {
                self.status = outcome(&status).into();
            }
            (
                Operation::RetireRetainingReport(id),
                Reply::PlanReportChangeResult {
                    plan_id,
                    action: PlanReportAction::RetireRetaining,
                    status,
                    ..
                },
            ) if id == &plan_id => {
                if status == "plan_retired_report_retained" {
                    self.after_change(host, pending.context, "Plan retired and report retained.");
                } else {
                    self.status = outcome(&status).into();
                }
            }
            (Operation::Catalog, reply) => {
                match PlanController::catalog_entries(&reply, &pending.context) {
                    Ok(Some(plans)) => {
                        self.catalog = plans.to_vec();
                        self.loaded = true;
                        if self.status == "Loading project plans…" {
                            self.status.clear();
                        }
                    }
                    Ok(None) => self.pending = Some(pending),
                    Err(PlanReviewError::Server(status)) => self.status = outcome(&status).into(),
                    Err(error) => self.status = error.to_string(),
                }
            }
            (
                Operation::Create,
                Reply::PlanResult {
                    plan_id: None,
                    status,
                },
            ) => {
                self.status = outcome(&status).into();
            }
            (
                Operation::Create,
                Reply::PlanResult {
                    plan_id: Some(id),
                    status,
                },
            ) if status == "plan_saved" => {
                self.saved_plan = Some(id);
                self.after_change(host, pending.context, "Plan saved.");
            }
            (
                Operation::Retire(id),
                Reply::PlanResult {
                    plan_id: Some(result),
                    status,
                },
            ) if id == &result => {
                if status == "plan_retired" {
                    self.after_change(host, pending.context, "Plan retired.");
                } else {
                    self.status = outcome(&status).into();
                }
            }
            (
                Operation::ProposeRepair(id) | Operation::ReviewReportProcedure(id),
                Reply::PlanResult {
                    plan_id: Some(received),
                    status,
                },
            ) if id == &received => {
                self.status = outcome(&status).into();
            }
            (Operation::Review(_), reply) => match self.controller.observe(&reply) {
                Ok(Some(next)) => {
                    host.send(next);
                    self.pending = Some(pending);
                }
                Ok(None) if self.controller.reviewed().is_some() => {
                    self.status.clear();
                }
                Ok(None) => self.pending = Some(pending),
                Err(error) => {
                    self.controller = PlanController::default();
                    self.status = error.to_string();
                }
            },
            (Operation::Bind(intent), reply @ Reply::PlanSelectionResult { .. }) => {
                match self.selection.observe(&reply) {
                    Ok(false) => self.pending = Some(pending),
                    Ok(true) => {
                        let live = exact_proposal(
                            host,
                            &pending.context,
                            &intent.proposal_id,
                            &intent.proposal_digest,
                        )
                        .is_some();
                        if let Some(selection_id) = self.selection.selection_id().filter(|_| live) {
                            self.binding = Some(Binding {
                                selection_id: selection_id.into(),
                                plan_id: intent.plan_id.clone(),
                                node_id: intent.node_id.clone(),
                                proposal_id: intent.proposal_id.clone(),
                                proposal_digest: intent.proposal_digest.clone(),
                                text: intent.text.clone(),
                                prepared: false,
                            });
                            self.status =
                                "Suggestion bound. Review it and approve when ready.".into();
                        } else {
                            self.selection.reset();
                            self.status = "The bound suggestion is no longer available.".into();
                        }
                    }
                    Err(error) => {
                        self.selection.reset();
                        self.status = error.to_string();
                    }
                }
            }
            (
                Operation::Approve(binding),
                Reply::PlanApprovalResult {
                    context,
                    selection_id,
                    proposal_id,
                    status,
                },
            ) if context == pending.context && selection_id == binding.selection_id => {
                self.selection.reset();
                if status == "handoff_sent"
                    && proposal_id.as_deref() == Some(binding.proposal_id.as_str())
                {
                    self.after_change(
                        host,
                        pending.context,
                        "Open the approved task draft in Needs your attention.",
                    );
                } else {
                    self.controller = PlanController::default();
                    self.status = outcome(&status).into();
                }
            }
            (
                Operation::Export { plan_id, receiver },
                Reply::PlanTransferOffer {
                    context,
                    plan_id: received_id,
                    receiver: received_receiver,
                    code,
                    expires_in_ms,
                    status,
                },
            ) if &received_id == plan_id
                && context == pending.context
                && &received_receiver == receiver =>
            {
                match code.filter(|code| {
                    status == "plan_transfer_offered" && crate::valid_transfer_code(code)
                }) {
                    Some(code) if (1..=300_000).contains(&expires_in_ms) => {
                        self.transfer = Some(TransferCode {
                            plan_id: received_id,
                            code,
                            expires: Instant::now() + Duration::from_millis(expires_in_ms),
                        });
                        self.status = "Plan transfer code created.".into();
                    }
                    _ => self.status = outcome(&status).into(),
                }
            }
            (
                Operation::Claim(expected),
                Reply::PlanTransferResult {
                    context,
                    code,
                    plan_id,
                    status,
                },
            ) if &code == expected && context == pending.context => {
                if status == "plan_transfer_claimed"
                    && plan_id.as_deref().is_some_and(crate::identifier)
                {
                    self.after_change(
                        host,
                        pending.context,
                        "Plan claimed. Review it in this pane.",
                    );
                } else {
                    self.status = outcome(&status).into();
                }
            }
            _ => self.pending = Some(pending),
        }
    }

    fn observe_report_recovery(&mut self, pending: Pending, reply: Reply) {
        let Operation::ReportRecovery {
            action,
            plan_id: expected_id,
            report_digest: expected_digest,
            ..
        } = pending.operation
        else {
            return;
        };
        match reply {
            Reply::PlanReportRecoveryOffer {
                context,
                plan_id,
                report_digest,
                code,
                ..
            } if action == PlanReportRecoveryAction::Export
                && Some(&plan_id) == expected_id.as_ref()
                && Some(&report_digest) == expected_digest.as_ref()
                && context == pending.context
                && crate::valid_transfer_code(&code) =>
            {
                self.retained_reports.recovery_offer = Some(ReportRecoveryCode {
                    plan_id,
                    report_digest,
                    code,
                });
                self.retained_reports.status =
                    "Report recovery code created. Save it before closing this pane.".into();
            }
            Reply::PlanReportRecoveryResult {
                context,
                plan_id,
                action: received,
                status,
                ..
            } if context == pending.context && received == action => {
                match (action, status.as_str(), plan_id) {
                    (PlanReportRecoveryAction::Claim, "report_access_recovered", Some(_)) => {
                        self.retained_catalog_digest = None;
                        self.retained_reports = RetainedReportsView::default();
                        self.retained_reports.status =
                            "Report access recovered in this pane.".into();
                    }
                    (PlanReportRecoveryAction::Cancel, "report_recovery_cancelled", _) => {
                        self.retained_reports.status = "Report recovery code cancelled.".into();
                    }
                    (_, "report_recovery_owner_connected", _) => {
                        self.retained_reports.status =
                            "Close the owning window before recovering report access.".into();
                    }
                    (_, "report_recovery_catalog_stale", _) => {
                        self.retained_catalog_digest = None;
                        self.retained_reports.status =
                            "Retained reports changed. Load the catalog again.".into();
                    }
                    (_, "report_recovery_unavailable", _) => {
                        self.retained_reports.status =
                            "This report recovery request is unavailable in this pane.".into();
                    }
                    _ => {
                        self.retained_reports.status =
                            "Eva could not complete the report recovery request.".into()
                    }
                }
            }
            _ => {
                self.retained_reports.status =
                    "Eva returned an unexpected report recovery response.".into()
            }
        }
    }

    fn observe_report_release(&mut self, pending: Pending, reply: Reply) {
        match (pending.operation, reply) {
            (
                Operation::PreviewReportRelease {
                    plan_id: expected_id,
                    report_digest: expected_digest,
                },
                Reply::PlanReportReleaseReview {
                    context,
                    plan_id,
                    report_digest,
                    release_digest,
                },
            ) if context == pending.context
                && plan_id == expected_id
                && report_digest == expected_digest
                && report_digest_valid(&report_digest)
                && report_digest_valid(&release_digest) =>
            {
                self.retained_reports.release_approval = Some(ReportReleaseApproval {
                    plan_id,
                    report_digest,
                    release_digest,
                });
                self.retained_reports.status.clear();
            }
            (
                Operation::ReleaseReport(expected_id),
                Reply::PlanReportReleaseResult {
                    context,
                    plan_id,
                    action: PlanReportReleaseAction::Release,
                    status,
                },
            ) if context == pending.context
                && plan_id == expected_id
                && status == "plan_report_access_released" =>
            {
                self.report_released(&plan_id, None);
            }
            (_, Reply::PlanReportReleaseResult { status, .. }) => {
                self.retained_reports.status = match status.as_str() {
                    "plan_report_release_not_prepared" | "plan_report_release_digest_mismatch" => {
                        "Review report access again before releasing it."
                    }
                    "plan_report_access_unavailable" => {
                        "This report no longer has retained access in this pane."
                    }
                    _ => "Eva could not release report access.",
                }
                .into();
            }
            _ => {
                self.retained_reports.status =
                    "The report access review changed. Load the catalog again.".into()
            }
        }
    }

    fn report_released(&mut self, plan_id: &str, report_digest: Option<&str>) {
        if self.memory_report_source.as_ref().is_some_and(|source| {
            source.plan_id.as_deref() == Some(plan_id)
                || report_digest == Some(source.digest.as_str())
                || source.plan_id.is_none()
        }) {
            self.memory_source_error("Report access was released. The source is no longer shown.");
            if self
                .pending
                .as_ref()
                .is_some_and(|pending| pending.operation.is_memory_source())
            {
                self.pending = None;
            }
        }
        self.retained_catalog_digest = None;
        self.opened_report
            .take_if(|opened| opened.plan_id == plan_id);
        let reports = &mut self.retained_reports;
        reports.rows.retain(|entry| {
            entry.plan_id != plan_id
                || report_digest.is_some_and(|digest| digest != entry.report_digest)
        });
        reports.report.take_if(|report| report.plan_id == plan_id);
        reports
            .release_approval
            .take_if(|approval| approval.plan_id == plan_id);
        reports
            .recovery_offer
            .take_if(|offer| offer.plan_id == plan_id);
        if let Some(pending) = self.pending.take_if(|pending| match &pending.operation {
            Operation::ListReports(_) => true,
            Operation::ReadReport {
                plan_id: pending_id,
                ..
            }
            | Operation::PreviewReportRelease {
                plan_id: pending_id,
                ..
            }
            | Operation::ReviewReportProcedure(pending_id)
            | Operation::ReleaseReport(pending_id) => pending_id == plan_id,
            Operation::ReportRecovery {
                plan_id: Some(id), ..
            } => id == plan_id,
            _ => false,
        }) {
            if matches!(pending.operation, Operation::ListReports(_)) {
                reports.loaded = false;
            }
        }
        reports.status = "Report access released.".into();
    }

    fn observe_report_page(&mut self, host: &mut SharedHost, pending: Pending, reply: Reply) {
        if let Reply::PlanReportResult { status, .. } = reply {
            self.retained_reports.status = match status.as_str() {
                "plan_report_catalog_stale" => "Retained reports changed. Load the catalog again.",
                "plan_report_not_found" | "plan_report_unreadable" => {
                    "The sealed report is unavailable."
                }
                "plan_scope_mismatch" | "stale_context" => {
                    "The report is unavailable in this pane."
                }
                _ => "Eva could not read the retained reports.",
            }
            .into();
            return;
        }
        let Pending {
            operation,
            context,
            deadline,
        } = pending;
        let (operation, request) = match operation {
            Operation::ListReports(mut buffer) => match buffer.page(reply) {
                Ok(true) => {
                    let catalog = buffer.into_catalog().expect("validated catalog");
                    self.retained_catalog_digest = Some(catalog.catalog_digest);
                    self.retained_reports.status = if catalog.reports.is_empty() {
                        "No retained reports in this pane.".into()
                    } else {
                        String::new()
                    };
                    self.retained_reports.loaded = true;
                    self.retained_reports.rows = catalog.reports;
                    return;
                }
                Ok(false) => {
                    let request = buffer.request();
                    (Operation::ListReports(buffer), request)
                }
                Err(error) => {
                    self.retained_reports.status = error.to_string();
                    return;
                }
            },
            Operation::ReadReport {
                plan_id,
                mut buffer,
            } => match buffer.page(reply) {
                Ok(true) => {
                    let value: serde_json::Value =
                        serde_json::from_slice(buffer.bytes().expect("validated sealed report"))
                            .expect("validated report JSON");
                    let digest = buffer
                        .report_digest()
                        .expect("complete verified report digest")
                        .to_owned();
                    self.opened_report = Some(OpenedReport {
                        context: context.clone(),
                        generation: host.gate.connection_generation(),
                        withdrawal: host.work_card_withdrawal_generation(),
                        plan_id: plan_id.clone(),
                        digest,
                    });
                    self.retained_reports.report = Some(RetainedReportView {
                        procedure_digest: None,
                        plan_id,
                        text: Arc::from(companion_client::terminal_safe_json(&value)),
                    });
                    self.retained_reports.status.clear();
                    return;
                }
                Ok(false) => {
                    let request = buffer.request();
                    (Operation::ReadReport { plan_id, buffer }, request)
                }
                Err(error) => {
                    self.retained_reports.status = error.to_string();
                    return;
                }
            },
            _ => unreachable!("non-report operation"),
        };
        host.send(request);
        self.pending = Some(Pending {
            operation,
            context,
            deadline,
        });
    }

    fn control_transferred(&mut self, host: &mut SharedHost, plan_id: &str) {
        self.catalog.retain(|row| row.plan_id != plan_id);
        self.transfer.take_if(|offer| offer.plan_id == plan_id);
        self.recovery_offer
            .take_if(|saved| saved.offer.plan_id == plan_id);
        self.prepared_retention
            .take_if(|prepared| prepared.plan_id == plan_id);
        if self
            .controller
            .reviewed()
            .is_some_and(|review| review.plan_id() == plan_id)
        {
            self.controller = PlanController::default();
        }
        if let Some(binding) = self.binding.take_if(|binding| binding.plan_id == plan_id) {
            self.selection.reset();
            host.proposals.discard_bound_handoff(&binding.proposal_id);
        }
        if let Some(pending) = self.pending.take_if(|pending| match &pending.operation {
            Operation::Review(id)
            | Operation::SealReport(id)
            | Operation::PreviewReportRetention { plan_id: id, .. }
            | Operation::RetireRetainingReport(id)
            | Operation::ProposeRepair(id)
            | Operation::ReviewReportProcedure(id)
            | Operation::Retire(id)
            | Operation::Export { plan_id: id, .. } => id == plan_id,
            Operation::PrepareNode { plan_id: id, .. } => id == plan_id,
            Operation::Bind(intent) => intent.plan_id == plan_id,
            Operation::Approve(binding) => binding.plan_id == plan_id,
            Operation::Recovery {
                plan_id: Some(id), ..
            } => id == plan_id,
            _ => false,
        }) {
            match pending.operation {
                Operation::Review(_) => self.controller = PlanController::default(),
                Operation::Bind(intent) => {
                    self.selection.reset();
                    host.proposals.discard_bound_handoff(&intent.proposal_id);
                }
                _ => {}
            }
        }
        self.status = "Plan control moved to the receiving pane.".into();
    }

    fn after_change(&mut self, host: &mut SharedHost, context: ContextRef, status: &str) {
        self.catalog.clear();
        self.loaded = false;
        self.controller = PlanController::default();
        self.prepared_retention = None;
        self.prepared_binding = None;
        self.binding = None;
        self.status = status.into();
        match PlanController::catalog_request(context.clone()) {
            Ok(request) => self.queue(host, context, request, Operation::Catalog),
            Err(error) => self.status = error.to_string(),
        }
    }
}

fn recovery_request_id() -> String {
    format!("plan-recovery-{}", uuid::Uuid::new_v4())
}

fn bind_dropdown_id(id: &str) -> bool {
    !id.starts_with("repair-")
}

fn repair_candidate(node: &PlanNodeView) -> bool {
    node.operation_id.is_some()
        && node
            .proof
            .as_ref()
            .is_some_and(|proof| proof.task_id.is_some())
        && matches!(node.state.as_str(), "failed" | "in_flight" | "unknown")
}

fn repair_request(
    controller: &PlanController,
    context: &ContextRef,
    plan_id: String,
    node_id: String,
) -> Result<Request, String> {
    let review = controller
        .reviewed()
        .filter(|review| review.plan_id() == plan_id && review.context() == context)
        .ok_or("Review this plan in the current project before preparing a repair.")?;
    if let Some(failures) = review.repair_failures() {
        let failure = failures
            .iter()
            .find(|failure| failure.node_id == node_id)
            .ok_or(
                "Review a node with an authenticated failed validation before preparing a repair.",
            )?;
        return Ok(Request::PlanRepairProposeReviewed {
            context: review.context().clone(),
            plan_id,
            node_id,
            evidence_digest: review.evidence_digest().into(),
            repair_digest: failure.repair_digest.clone(),
        });
    }
    if !review
        .nodes()
        .iter()
        .any(|node| node.node_id == node_id && repair_candidate(node))
    {
        return Err("Choose a node with a reviewed executor task that can be repaired.".into());
    }
    Ok(Request::PlanRepairPropose {
        context: review.context().clone(),
        plan_id,
        node_id,
        evidence_digest: review.evidence_digest().into(),
    })
}

fn exact_proposal<'a>(
    host: &'a SharedHost,
    context: &ContextRef,
    id: &str,
    digest: &str,
) -> Option<&'a CognitionProposal> {
    host.proposals
        .handoff_proposal(id, context)
        .filter(|proposal| proposal.digest == digest)
}

fn flag_off(flag: &bool) -> bool {
    !*flag
}

fn outcome(status: &str) -> &'static str {
    match status {
        "plan_report_procedure_reviewed" => {
            "Procedure prepared. Review it in Eva before approving memory storage."
        }
        "plan_repair_proposed" => "Repair suggestion prepared. Review it in Eva before approving.",
        "plan_repair_unavailable" => {
            "Review a bound node with a recorded failed verification before preparing a repair."
        }
        "plan_repair_stale" => "The failed verification changed. Review the plan again.",
        "stale_context" | "plan_scope_mismatch" => {
            "The project context changed. Load its plans again."
        }
        "invalid_plan" => "Check the task IDs, descriptions and dependencies.",
        "plan_store_full" => "This workspace has reached its saved plan limit.",
        "plan_retirement_stale" => "The plan changed. Review it again before retiring it.",
        "plan_report_not_found" => "Seal the completed plan report before previewing retention.",
        "plan_report_stale" => "The report evidence changed. Review the plan again.",
        "plan_report_incomplete" => "Complete and review the plan before sealing its report.",
        "plan_report_retention_not_prepared" | "plan_report_retention_digest_mismatch" => {
            "Review report retention again before retiring the plan."
        }
        "plan_report_access_full" => "This workspace has reached its retained report limit.",
        "plan_recovery_owner_connected" => {
            "Close the owning pane's connection before recovering this plan."
        }
        "plan_recovery_unavailable" => "This recovery code is unavailable for the current project.",
        "plan_evidence_stale" | "plan_node_not_ready" => {
            "The node or its evidence changed. Review the plan again."
        }
        "proposal_stale" | "plan_selection_stale" => {
            "The selection changed. Review a current suggestion and bind it again."
        }
        "plan_transfer_receiver_unavailable" => {
            "Open the receiving pane in this project and use its current address."
        }
        "plan_transfer_stale" | "plan_transfer_invalid" | "plan_transfer_expired" => {
            "The transfer is unavailable. Review the plan and create a fresh code."
        }
        _ => "Eva could not confirm the plan request. Load the current plans again.",
    }
}
#[cfg(test)]
mod repair_tests {
    use super::*;
    use crate::{PlanOperationProof, PlanReceiptView};

    fn context() -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        }
    }
    fn reviewed() -> PlanController {
        let mut controller = PlanController::default();
        controller.begin_review("plan".into(), context()).unwrap();
        let node = PlanNodeView {
            node_id: "verify".into(),
            operation_id: Some("op-original".into()),
            state: "failed".into(),
            proof: Some(PlanOperationProof {
                origin: context(),
                task_id: Some("task-original".into()),
                owner_state: "failed".into(),
                report_revision: 3,
                receipt: Some(PlanReceiptView {
                    executor: "host".into(),
                    reference: "task-original".into(),
                    verified: false,
                }),
            }),
        };
        controller.observe(&Reply::PlanView { plan_id:"plan".into(),context:context(),
            plan_json:serde_json::json!({"schema_version":1,"tasks":[{"id":"verify","role":"testing","description":"Verify","dependencies":[]}]}).to_string(),
            nodes:vec![node.clone()],evidence_digest:Some("e".repeat(64)),retirement_digest:None }).unwrap();
        controller
            .observe(&Reply::PlanProofPage {
                prepared_goal_checks: None,
                plan_id: "plan".into(),
                context: context(),
                digest: "e".repeat(64),
                offset: 0,
                nodes: vec![node],
                next_offset: None,
            })
            .unwrap();
        controller
    }
    #[test]
    fn repair_action_uses_current_detailed_review_without_accepting_client_digest() {
        assert!(repair_request(
            &PlanController::default(),
            &context(),
            "plan".into(),
            "verify".into()
        )
        .is_err());
        let controller = reviewed();
        let request =
            repair_request(&controller, &context(), "plan".into(), "verify".into()).unwrap();
        assert!(
            matches!(request,Request::PlanRepairPropose { context:c,plan_id,node_id,evidence_digest }
            if c==context() && plan_id=="plan" && node_id=="verify" && evidence_digest=="e".repeat(64))
        );
        let mut foreign = context();
        foreign.revision += 1;
        assert!(repair_request(&controller, &foreign, "plan".into(), "verify".into()).is_err());
        assert!(repair_request(&controller, &context(), "other".into(), "verify".into()).is_err());
        assert!(repair_request(&controller, &context(), "plan".into(), "other".into()).is_err());
        assert!(serde_json::from_value::<Action>(serde_json::json!({"kind":"propose_repair","plan_id":"plan","node_id":"verify","evidence_digest":"forged"})).is_err());
    }
    #[test]
    fn repair_suggestions_stay_out_of_normal_bind_dropdown() {
        assert!(!bind_dropdown_id("repair-example"));
        assert!(bind_dropdown_id("proposal-example"));
        assert!(outcome("plan_repair_proposed").contains("before approving"));
        assert!(outcome("plan_repair_stale").contains("Review the plan again"));
    }

    #[test]
    fn repair_controls_follow_the_exact_reviewed_executor_task() {
        let controller = reviewed();
        let observed = controller.reviewed().unwrap();
        let mut review = Review {
            plan_id: observed.plan_id().into(),
            graph: observed.graph().clone(),
            nodes: observed.nodes().to_vec(),
            repair_failures: None,
            prepared_goal_checks: vec![],
            retirement_digest: None,
        };
        let node = &review.nodes[0];
        assert!(review.can_propose_repair(node));
        let node = node.clone();
        review.repair_failures = Some(vec![]);
        assert!(
            !review.can_propose_repair(&node),
            "negotiated empty evidence overrides legacy heuristic"
        );
        review.repair_failures = Some(vec![crate::PlanRepairFailure {
            node_id: node.node_id.clone(),
            operation_id: node.operation_id.clone().unwrap(),
            repair_digest: "a".repeat(64),
            validation_attempt: 2,
            exit_code: 7,
        }]);
        assert!(review.can_propose_repair(&node));
        assert_eq!(review.repair_failure(&node).unwrap().validation_attempt, 2);
        review.repair_failures = None;
        let node = &node;

        let mut stale = node.clone();
        stale.proof.as_mut().unwrap().report_revision += 1;
        assert!(repair_candidate(&stale));
        assert!(!review.can_propose_repair(&stale));
        for state in ["ready", "blocked", "completed", "cancelled"] {
            let mut ineligible = node.clone();
            ineligible.state = state.into();
            assert!(!repair_candidate(&ineligible));
        }
        let mut missing = node.clone();
        missing.proof.as_mut().unwrap().task_id = None;
        assert!(!repair_candidate(&missing));
    }
}

#[cfg(test)]
mod preparation_tests {
    use super::*;
    use std::sync::{mpsc, Arc};
    fn context() -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        }
    }
    fn host() -> (SharedHost, mpsc::Receiver<Request>) {
        let (tx, requests) = mpsc::sync_channel(64);
        let (_events, rx) = mpsc::sync_channel(64);
        let mut h = SharedHost {
            gate: crate::HostGate::new_modern(crate::Host {
                id: "host".into(),
                incarnation: 1,
                surface_id: "surface".into(),
                retirement: crate::RetirementCapability::None,
            }),
            tx,
            rx,
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            control_wake: None,
            failed: false,
            metadata: Arc::new(std::sync::Mutex::new([None, None, None])),
            dialogue: Default::default(),
            memory: Default::default(),
            context_access: Default::default(),
            plans: Default::default(),
            conversation: None,
            conversation_transfer: None,
            history_context: None,
            proactivity: None,
            withdrawal_generation: 0,
            history: Default::default(),
            voice_text: Default::default(),
            notices: Default::default(),
            proposals: Default::default(),
            handoffs: Default::default(),
            provider_card: Default::default(),
            owner_diagnostics: Default::default(),
            #[cfg(target_os = "linux")]
            wayland_challenge: None,
            handoff_generation: 0,
        };
        h.gate.boot = Some("boot".into());
        h.gate.admitted = true;
        h.gate.connection_nonce = Some("nonce".into());
        h.gate.proposals_supported = true;
        h.gate.delegation_supported = true;
        h.gate.plan_node_preparation_supported = true;
        (h, requests)
    }
    fn card() -> PlanWorkCard {
        let mut card = PlanWorkCard {
            loaded: true,
            catalog: vec![PlanCatalogEntry {
                plan_id: "plan".into(),
                label: "Plan".into(),
                state: "ready".into(),
                origin: context(),
                control: None,
                node_count: 2,
                counts: None,
                retirable: false,
                detail: None,
            }],
            ..Default::default()
        };
        card.controller
            .begin_review("plan".into(), context())
            .unwrap();
        let nodes = vec!["ready", "other"]
            .into_iter()
            .map(|id| PlanNodeView {
                node_id: id.into(),
                operation_id: None,
                state: "ready".into(),
                proof: None,
            })
            .collect::<Vec<_>>();
        let tasks=vec!["ready","other"].into_iter().map(|id|serde_json::json!({"id":id,"role":"coding","description":"Intended scoped work","dependencies":[]})).collect::<Vec<_>>();
        card.controller
            .observe(&Reply::PlanView {
                plan_id: "plan".into(),
                context: context(),
                plan_json: serde_json::json!({"schema_version":1,"tasks":tasks}).to_string(),
                nodes: nodes.clone(),
                evidence_digest: Some("e".repeat(64)),
                retirement_digest: None,
            })
            .unwrap();
        card.controller
            .observe(&Reply::PlanProofPage {
                prepared_goal_checks: None,
                plan_id: "plan".into(),
                context: context(),
                digest: "e".repeat(64),
                offset: 0,
                nodes,
                next_offset: None,
            })
            .unwrap();
        card
    }
    fn complete(card: &mut PlanWorkCard, host: &mut SharedHost, request: Request, selection: &str) {
        let Request::PlanPrepareNode {
            request_id,
            context,
            plan_id,
            node_id,
            evidence_digest,
        } = request
        else {
            panic!("preparation only")
        };
        let reply = Reply::PlanNodePreparationResult {
            request_id,
            context,
            plan_id,
            node_id,
            evidence_digest,
            status: "plan_node_prepared".into(),
            prepared: Some(crate::PreparedPlanNode {
                selection_id: selection.into(),
                proposal_id: format!("proposal-{selection}"),
                title: "Review task".into(),
                goal: "Exact approved composer goal".into(),
            }),
        };
        let pending = card.pending.take().unwrap();
        card.observe(host, pending, reply);
    }
    fn source_row(digest: &str) -> crate::MemoryManagementEntry {
        let source = format!("retained-plan-report:{digest}");
        crate::MemoryManagementEntry {
            entry: crate::MemoryEntry {
                id: 9,
                revision: 2,
                scope: crate::MemoryScope::Project("project".into()),
                key: format!("procedure-{digest}"),
                value: "Reviewed procedure".into(),
                source_event_id: source.clone(),
                consent_status: "confirmed".into(),
                created_at: 1,
                expires_at: None,
            },
            metadata: Some(crate::MemoryManagementMetadata {
                kind: crate::MemoryManagementKind::Procedure,
                origin: crate::MemoryManagementOrigin::User,
                source_refs: vec![source],
                updated_at: None,
                confidence: None,
            }),
        }
    }
    fn source_catalog(ctx: &ContextRef, digest: &str, available: bool) -> Reply {
        Reply::PlanReportCatalogPage {
            context: ctx.clone(),
            offset: 0,
            catalog_digest: "c".repeat(64),
            reports: vec![crate::RetainedPlanReportEntry {
                plan_id: "source-plan".into(),
                report_digest: digest.into(),
                available,
                label: available.then(|| "Source plan".into()),
            }],
            next_offset: None,
        }
    }
    #[test]
    fn memory_report_source_uses_fresh_authorized_catalog_then_verified_bytes_inline() {
        use sha2::{Digest, Sha256};
        let (mut host, requests) = host();
        host.gate.retained_plan_reports_supported = true;
        host.gate.plan_report_release_supported = true;
        let ctx = context();
        let bytes = "{\"schema_version\":1}";
        let digest = format!("{:x}", Sha256::digest(bytes.as_bytes()));
        let row = source_row(&digest);
        let mut card = PlanWorkCard::default();
        card.sync_report_scope(&host, Some(&ctx));
        card.retained_reports.status = "Normal report view unchanged".into();
        assert!(card.can_open_memory_report_source(&host, &ctx, &row));
        assert!(card.memory_report_source_view(&host, &ctx, &row).is_none());
        card.open_memory_report_source(&mut host, &ctx, &row, Instant::now())
            .unwrap();
        assert!(matches!(
            requests.try_recv().unwrap(),
            Request::PlanReportCatalog {
                offset: 0,
                catalog_digest: None,
                ..
            }
        ));
        assert!(card
            .open_memory_report_source(&mut host, &ctx, &row, Instant::now())
            .is_err());
        let pending = card.pending.take().unwrap();
        card.observe(&mut host, pending, source_catalog(&ctx, &digest, true));
        assert!(
            matches!(requests.try_recv().unwrap(),Request::PlanReportRead {plan_id,report_digest:Some(d),offset:0,..} if plan_id=="source-plan"&&d==digest)
        );
        let pending = card.pending.take().unwrap();
        card.observe(
            &mut host,
            pending,
            Reply::PlanReportPage {
                plan_id: "source-plan".into(),
                context: ctx.clone(),
                digest: digest.clone(),
                offset: 0,
                data: bytes.into(),
                next_offset: None,
            },
        );
        let view = card.memory_report_source_view(&host, &ctx, &row).unwrap();
        assert!(view.text.as_ref().unwrap().contains("schema_version"));
        assert_eq!(card.retained_reports.status, "Normal report view unchanged");
        assert!(card.retained_reports.rows.is_empty() && card.retained_reports.report.is_none());
        assert!(requests.try_recv().is_err());
        let mut changed = row.clone();
        changed.entry.revision += 1;
        assert!(card
            .memory_report_source_view(&host, &ctx, &changed)
            .is_none());
        let revised = ContextRef {
            revision: ctx.revision + 1,
            ..ctx.clone()
        };
        assert!(card
            .memory_report_source_view(&host, &revised, &row)
            .is_none());
        card.report_released("source-plan", Some(&digest));
        assert!(card
            .memory_report_source_view(&host, &ctx, &row)
            .unwrap()
            .text
            .is_none());
    }
    #[test]
    fn memory_report_source_refuses_unavailable_wrong_scope_and_lost_admission() {
        let (mut host, requests) = host();
        host.gate.retained_plan_reports_supported = true;
        host.gate.plan_report_release_supported = true;
        let ctx = context();
        let digest = "a".repeat(64);
        let row = source_row(&digest);
        let mut card = PlanWorkCard::default();
        host.gate.plan_report_release_supported = false;
        assert!(!card.can_open_memory_report_source(&host, &ctx, &row));
        assert!(card
            .open_memory_report_source(&mut host, &ctx, &row, Instant::now())
            .is_err());
        host.gate.plan_report_release_supported = true;
        let mut wrong = row.clone();
        wrong.entry.scope = crate::MemoryScope::Project("other".into());
        assert!(!card.can_open_memory_report_source(&host, &ctx, &wrong));
        assert!(card
            .open_memory_report_source(&mut host, &ctx, &wrong, Instant::now())
            .is_err());
        card.open_memory_report_source(&mut host, &ctx, &row, Instant::now())
            .unwrap();
        requests.try_recv().unwrap();
        let pending = card.pending.take().unwrap();
        card.observe(&mut host, pending, source_catalog(&ctx, &digest, false));
        assert!(card
            .memory_report_source_view(&host, &ctx, &row)
            .unwrap()
            .text
            .is_none());
        assert!(requests.try_recv().is_err());
        card.open_memory_report_source(&mut host, &ctx, &row, Instant::now())
            .unwrap();
        requests.try_recv().unwrap();
        let late = card.pending.take().unwrap();
        host.withdrawal_generation += 1;
        card.observe(&mut host, late, source_catalog(&ctx, &digest, true));
        assert!(card.memory_report_source_view(&host, &ctx, &row).is_none());
        assert!(requests.try_recv().is_err());
        host.gate.retained_plan_reports_supported = false;
        assert!(!card.can_open_memory_report_source(&host, &ctx, &row));
    }

    #[test]
    fn report_procedure_requires_open_verified_current_scope_and_explicit_action() {
        let (mut host, requests) = host();
        host.gate.retained_plan_reports_supported = true;
        host.gate.plan_report_procedure_supported = true;
        let ctx = context();
        let digest = "a".repeat(64);
        let mut card = PlanWorkCard::default();
        card.sync_report_scope(&host, Some(&ctx));
        card.retained_reports.loaded = true;
        card.retained_reports.rows = vec![crate::RetainedPlanReportEntry {
            plan_id: "plan".into(),
            report_digest: digest.clone(),
            available: true,
            label: Some("Plan".into()),
        }];
        let action = || Action::ReviewReportProcedure {
            plan_id: "plan".into(),
            report_digest: digest.clone(),
        };
        assert!(
            card.begin(&mut host, ctx.clone(), action()).is_err(),
            "catalog alone is insufficient"
        );
        card.retained_reports.report = Some(RetainedReportView {
            plan_id: "plan".into(),
            procedure_digest: None,
            text: Arc::from("verified report"),
        });
        assert!(
            card.begin(&mut host, ctx.clone(), action()).is_err(),
            "display alone is insufficient"
        );
        card.opened_report = Some(OpenedReport {
            context: ctx.clone(),
            generation: host.gate.connection_generation(),
            withdrawal: host.work_card_withdrawal_generation(),
            plan_id: "plan".into(),
            digest: digest.clone(),
        });
        assert_eq!(
            card.view(&host, &ctx)
                .unwrap()
                .retained_reports
                .unwrap()
                .report
                .unwrap()
                .procedure_digest,
            Some(digest.clone())
        );
        assert!(
            requests.try_recv().is_err(),
            "rendering never proposes memory"
        );
        assert!(card
            .begin(
                &mut host,
                ctx.clone(),
                Action::ReviewReportProcedure {
                    plan_id: "plan".into(),
                    report_digest: "b".repeat(64)
                }
            )
            .is_err());
        host.gate.plan_report_procedure_supported = false;
        assert!(card.procedure_digest(&host, &ctx, "plan").is_none());
        assert!(card.begin(&mut host, ctx.clone(), action()).is_err());
        host.gate.plan_report_procedure_supported = true;
        host.withdrawal_generation += 1;
        assert!(card.begin(&mut host, ctx.clone(), action()).is_err());
        host.withdrawal_generation -= 1;
        card.retained_reports.rows[0].available = false;
        assert!(card.begin(&mut host, ctx.clone(), action()).is_err());
        card.retained_reports.rows[0].available = true;
        card.begin(&mut host, ctx.clone(), action()).unwrap();
        assert!(
            matches!(requests.try_recv().unwrap(),Request::PlanReportProcedureReview { context,plan_id,report_digest } if context==ctx && plan_id=="plan" && report_digest==digest)
        );
        assert!(
            requests.try_recv().is_err(),
            "no memory approval or task execution is sent"
        );
        assert!(
            card.begin(&mut host, ctx.clone(), action()).is_err(),
            "pending requests do not duplicate"
        );
        card.report_released("plan", Some(&digest));
        assert!(card.opened_report.is_none() && card.pending.is_none());
        assert!(card.begin(&mut host, ctx, action()).is_err());
    }

    #[test]
    fn goal_evidence_labels_are_static_and_bound_to_exact_node_operation() {
        let mut node = PlanNodeView {
            node_id: "node".into(),
            operation_id: Some("op".into()),
            state: "unknown".into(),
            proof: Some(crate::PlanOperationProof {
                origin: context(),
                task_id: None,
                owner_state: "unknown".into(),
                report_revision: 1,
                receipt: None,
            }),
        };
        for (verdict, label) in [
            (
                crate::PreparedGoalVerdict::Awaiting,
                "Saved goal check pending",
            ),
            (crate::PreparedGoalVerdict::Matched, "Saved goal matches"),
            (crate::PreparedGoalVerdict::Mismatch, "Saved goal differs"),
        ] {
            let review = Review {
                plan_id: "plan".into(),
                graph: serde_json::json!({}),
                nodes: vec![node.clone()],
                retirement_digest: None,
                repair_failures: None,
                prepared_goal_checks: vec![crate::PreparedGoalCheck {
                    node_id: "node".into(),
                    operation_id: "op".into(),
                    verdict,
                }],
            };
            assert_eq!(review.prepared_goal_label(&node), Some(label));
            node.operation_id = Some("other".into());
            assert_eq!(review.prepared_goal_label(&node), None);
            node.operation_id = Some("op".into());
        }
    }

    #[test]
    fn prepared_binding_requires_separate_approval_without_public_proposals_and_can_replace() {
        let (mut host, requests) = host();
        let mut card = card();
        card.begin(
            &mut host,
            context(),
            Action::PrepareNode {
                plan_id: "plan".into(),
                node_id: "ready".into(),
            },
        )
        .unwrap();
        complete(
            &mut card,
            &mut host,
            requests.try_recv().unwrap(),
            "selection-one",
        );
        assert!(host.proposals.proposals().next().is_none());
        let shown = card.view(&host, &context()).unwrap().binding.unwrap();
        assert!(shown.prepared);
        assert!(shown.text.contains("Exact approved composer goal"));
        card.begin(
            &mut host,
            context(),
            Action::PrepareNode {
                plan_id: "plan".into(),
                node_id: "other".into(),
            },
        )
        .unwrap();
        assert!(card
            .begin(
                &mut host,
                context(),
                Action::Approve {
                    selection_id: "selection-one".into()
                }
            )
            .is_err());
        complete(
            &mut card,
            &mut host,
            requests.try_recv().unwrap(),
            "selection-two",
        );
        assert!(card
            .begin(
                &mut host,
                context(),
                Action::Approve {
                    selection_id: "selection-one".into()
                }
            )
            .is_err());
        card.begin(
            &mut host,
            context(),
            Action::Approve {
                selection_id: "selection-two".into(),
            },
        )
        .unwrap();
        assert!(
            matches!(requests.try_recv().unwrap(),Request::PlanApproveSelected{selection_id,..} if selection_id=="selection-two")
        );
        assert!(requests.try_recv().is_err());
        assert!(host.proposals.proposals().next().is_none());
    }
    #[test]
    fn prepared_binding_is_hidden_or_retired_after_scope_review_and_connection_change() {
        for change in 0..4 {
            let (mut host, requests) = host();
            let mut card = card();
            card.begin(
                &mut host,
                context(),
                Action::PrepareNode {
                    plan_id: "plan".into(),
                    node_id: "ready".into(),
                },
            )
            .unwrap();
            complete(
                &mut card,
                &mut host,
                requests.try_recv().unwrap(),
                "selection",
            );
            if change == 0 {
                let mut foreign = context();
                foreign.revision += 1;
                assert!(card.view(&host, &foreign).unwrap().binding.is_none());
            }
            if change == 1 {
                card.begin(
                    &mut host,
                    context(),
                    Action::Review {
                        plan_id: "plan".into(),
                    },
                )
                .unwrap();
                assert!(card.binding.is_none());
            }
            if change == 3 {
                host.withdrawal_generation += 1;
                assert!(card.view(&host, &context()).unwrap().binding.is_none());
            }
            if change == 2 {
                host.gate.plan_node_preparation_supported = false;
                assert!(card.view(&host, &context()).unwrap().binding.is_none());
                assert!(card
                    .begin(
                        &mut host,
                        context(),
                        Action::Approve {
                            selection_id: "selection".into()
                        }
                    )
                    .is_err());
            }
        }
    }
}
