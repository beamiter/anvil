//! Bounded plan replies tagged with the work-card generation that requested
//! them. Old pending tags survive context changes so a late legacy PlanResult
//! cannot be mistaken for a new project's creation or retirement result.
use companion_protocol::{
    ContextRef, PlanRecoveryAction, PlanReportAction, PlanReportRecoveryAction,
    PlanReportReleaseAction, Reply, Request,
};
use std::collections::VecDeque;

const LIMIT: usize = 32;
struct Pending {
    context: ContextRef,
    generation: u64,
    kind: Expected,
}
enum Expected {
    PrepareNode {
        request_id: String,
        plan_id: String,
        node_id: String,
        evidence_digest: String,
    },
    Catalog,
    ReportRecovery {
        request_id: String,
        id: Option<String>,
        report_digest: Option<String>,
        action: PlanReportRecoveryAction,
    },
    Recovery {
        request_id: String,
        id: Option<String>,
        action: PlanRecoveryAction,
    },
    ReportRelease {
        id: String,
        action: PlanReportReleaseAction,
    },
    ReportChange {
        id: String,
        action: PlanReportAction,
    },
    ReportCatalog {
        offset: u32,
        digest: Option<String>,
    },
    Report {
        id: String,
        offset: u32,
        digest: Option<String>,
    },
    Export {
        id: String,
        receiver: ContextRef,
    },
    Claim(String),
    View(String),
    Proof {
        id: String,
        digest: String,
        offset: u32,
    },
    RepairProof {
        id: String,
        digest: String,
        offset: u32,
        snapshot: Option<String>,
    },
    Create,
    Result(String),
    Selection {
        request_id: String,
        plan_id: String,
        node_id: String,
        proposal_id: String,
        proposal_digest: String,
        evidence_digest: String,
    },
    Approval(String),
}
#[derive(Default)]
pub(crate) struct PlanMessages {
    context: Option<ContextRef>,
    generation: u64,
    pending: VecDeque<Pending>,
    replies: VecDeque<Reply>,
}
impl PlanMessages {
    pub fn context_changed(&mut self, context: &ContextRef) {
        if self.context.as_ref() != Some(context) {
            self.generation = self.generation.wrapping_add(1);
            self.context = Some(context.clone());
            self.replies.clear();
        }
    }
    pub fn withdrawn(&mut self) {
        if self.context.is_some() || !self.replies.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        self.context = None;
        self.replies.clear();
    }
    pub fn disconnected(&mut self) {
        self.withdrawn();
        self.pending.clear();
    }
    pub fn request(&mut self, request: &Request) -> Result<(), ()> {
        let (context, kind) = match request {
            Request::PlanPrepareNode {
                request_id,
                context,
                plan_id,
                node_id,
                evidence_digest,
            } => (
                context,
                Expected::PrepareNode {
                    request_id: request_id.clone(),
                    plan_id: plan_id.clone(),
                    node_id: node_id.clone(),
                    evidence_digest: evidence_digest.clone(),
                },
            ),
            Request::PlanCatalog { context } => (context, Expected::Catalog),
            Request::PlanReportRecoveryExport {
                request_id,
                context,
                plan_id,
                report_digest,
                ..
            } => (
                context,
                Expected::ReportRecovery {
                    request_id: request_id.clone(),
                    id: Some(plan_id.clone()),
                    report_digest: Some(report_digest.clone()),
                    action: PlanReportRecoveryAction::Export,
                },
            ),
            Request::PlanReportRecoveryCancel {
                request_id,
                context,
                plan_id,
                report_digest,
                ..
            } => (
                context,
                Expected::ReportRecovery {
                    request_id: request_id.clone(),
                    id: Some(plan_id.clone()),
                    report_digest: Some(report_digest.clone()),
                    action: PlanReportRecoveryAction::Cancel,
                },
            ),
            Request::PlanReportRecoveryClaim {
                request_id,
                context,
                ..
            } => (
                context,
                Expected::ReportRecovery {
                    request_id: request_id.clone(),
                    id: None,
                    report_digest: None,
                    action: PlanReportRecoveryAction::Claim,
                },
            ),
            Request::PlanRecoveryExport {
                request_id,
                context,
                plan_id,
                ..
            } => (
                context,
                Expected::Recovery {
                    request_id: request_id.clone(),
                    id: Some(plan_id.clone()),
                    action: PlanRecoveryAction::Export,
                },
            ),
            Request::PlanRecoveryCancel {
                request_id,
                context,
                plan_id,
                ..
            } => (
                context,
                Expected::Recovery {
                    request_id: request_id.clone(),
                    id: Some(plan_id.clone()),
                    action: PlanRecoveryAction::Cancel,
                },
            ),
            Request::PlanRecoveryClaim {
                request_id,
                context,
                ..
            } => (
                context,
                Expected::Recovery {
                    request_id: request_id.clone(),
                    id: None,
                    action: PlanRecoveryAction::Claim,
                },
            ),
            Request::PlanReportReleasePreview { context, plan_id } => (
                context,
                Expected::ReportRelease {
                    id: plan_id.clone(),
                    action: PlanReportReleaseAction::Preview,
                },
            ),
            Request::PlanReportRelease {
                context, plan_id, ..
            } => (
                context,
                Expected::ReportRelease {
                    id: plan_id.clone(),
                    action: PlanReportReleaseAction::Release,
                },
            ),
            Request::PlanReportSeal {
                context, plan_id, ..
            } => (
                context,
                Expected::ReportChange {
                    id: plan_id.clone(),
                    action: PlanReportAction::Seal,
                },
            ),
            Request::PlanReportRetentionPreview { context, plan_id } => (
                context,
                Expected::ReportChange {
                    id: plan_id.clone(),
                    action: PlanReportAction::PreviewRetention,
                },
            ),
            Request::PlanRetireRetainingReport {
                context, plan_id, ..
            } => (
                context,
                Expected::ReportChange {
                    id: plan_id.clone(),
                    action: PlanReportAction::RetireRetaining,
                },
            ),
            Request::PlanReportCatalog {
                context,
                offset,
                catalog_digest,
            } => (
                context,
                Expected::ReportCatalog {
                    offset: *offset,
                    digest: catalog_digest.clone(),
                },
            ),
            Request::PlanReportRead {
                context,
                plan_id,
                offset,
                report_digest,
            } => (
                context,
                Expected::Report {
                    id: plan_id.clone(),
                    offset: *offset,
                    digest: report_digest.clone(),
                },
            ),
            Request::PlanRead { context, plan_id } | Request::PlanReview { context, plan_id } => {
                (context, Expected::View(plan_id.clone()))
            }
            Request::PlanRepairProofRead {
                context,
                plan_id,
                digest,
                offset,
                repair_snapshot,
            } => (
                context,
                Expected::RepairProof {
                    id: plan_id.clone(),
                    digest: digest.clone(),
                    offset: *offset,
                    snapshot: repair_snapshot.clone(),
                },
            ),
            Request::PlanProofRead {
                context,
                plan_id,
                digest,
                offset,
            } => (
                context,
                Expected::Proof {
                    id: plan_id.clone(),
                    digest: digest.clone(),
                    offset: *offset,
                },
            ),
            Request::PlanSelectReviewed {
                request_id,
                context,
                plan_id,
                node_id,
                proposal_id,
                proposal_digest,
                evidence_digest,
            } => (
                context,
                Expected::Selection {
                    request_id: request_id.clone(),
                    plan_id: plan_id.clone(),
                    node_id: node_id.clone(),
                    proposal_id: proposal_id.clone(),
                    proposal_digest: proposal_digest.clone(),
                    evidence_digest: evidence_digest.clone(),
                },
            ),
            Request::PlanApproveSelected {
                context,
                selection_id,
            } => (context, Expected::Approval(selection_id.clone())),
            Request::PlanTransferExport {
                context,
                plan_id,
                receiver,
                ..
            } => (
                context,
                Expected::Export {
                    id: plan_id.clone(),
                    receiver: receiver.clone(),
                },
            ),
            Request::PlanTransferClaim { context, code } => {
                (context, Expected::Claim(code.clone()))
            }
            Request::PlanCreate { context, .. } => (context, Expected::Create),
            Request::PlanReportProcedureReview {
                context, plan_id, ..
            }
            | Request::PlanRepairProposeReviewed {
                context, plan_id, ..
            }
            | Request::PlanRepairPropose {
                context, plan_id, ..
            }
            | Request::PlanRetire {
                context, plan_id, ..
            }
            | Request::PlanSelect {
                context, plan_id, ..
            } => (context, Expected::Result(plan_id.clone())),
            _ => return Ok(()),
        };
        if self.pending.len() >= LIMIT {
            return Err(());
        }
        self.pending.push_back(Pending {
            context: context.clone(),
            generation: self.generation,
            kind,
        });
        Ok(())
    }
    pub fn is_reply(reply: &Reply) -> bool {
        matches!(
            reply,
            Reply::PlanCatalog { .. }
                | Reply::PlanCatalogResult { .. }
                | Reply::PlanNodePreparationResult { .. }
                | Reply::PlanReportCatalogPage { .. }
                | Reply::PlanReportPage { .. }
                | Reply::PlanReportResult { .. }
                | Reply::PlanReportRetentionReview { .. }
                | Reply::PlanReportChangeResult { .. }
                | Reply::PlanReportReleaseReview { .. }
                | Reply::PlanReportReleaseResult { .. }
                | Reply::RetainedPlanReportReleased { .. }
                | Reply::PlanView { .. }
                | Reply::PlanProofPage { .. }
                | Reply::PlanRepairProofPage { .. }
                | Reply::PlanResult { .. }
                | Reply::PlanSelectionResult { .. }
                | Reply::PlanApprovalResult { .. }
                | Reply::PlanReportRecoveryOffer { .. }
                | Reply::PlanReportRecoveryResult { .. }
                | Reply::PlanRecoveryOffer { .. }
                | Reply::PlanRecoveryResult { .. }
                | Reply::PlanTransferOffer { .. }
                | Reply::PlanTransferResult { .. }
                | Reply::PlanControlTransferred { .. }
        )
    }
    pub fn observe(&mut self, reply: Reply, enabled: bool) -> Result<bool, ()> {
        if let Reply::RetainedPlanReportReleased {
            plan_id,
            report_digest,
            ..
        } = &reply
        {
            if !companion_protocol::identifier(plan_id)
                || report_digest.len() != 64
                || !report_digest
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Ok(false);
            }
        }
        if let Reply::PlanControlTransferred { context, .. }
        | Reply::RetainedPlanReportReleased { context, .. } = &reply
        {
            if enabled && self.context.as_ref() == Some(context) {
                if self.replies.len() >= LIMIT {
                    return Err(());
                }
                self.replies.push_back(reply);
                return Ok(true);
            }
            return Ok(false);
        }
        let pending = match &reply {
            Reply::PlanRepairProofPage {
                context,
                plan_id,
                digest,
                offset,
                repair_snapshot,
                ..
            } => {
                if !enabled
                    || self.context.as_ref() != Some(context)
                    || repair_snapshot.len() != 64
                    || !repair_snapshot
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return Ok(false);
                }
                let index = self.pending.iter().position(|pending| {
                    pending.generation == self.generation && pending.context == *context
                        && matches!(&pending.kind, Expected::RepairProof { id, digest: expected_digest, offset: expected_offset, snapshot }
                            if id == plan_id && expected_digest == digest && expected_offset == offset
                                && match snapshot { Some(expected) => expected == repair_snapshot, None => *offset == 0 })
                });
                index.and_then(|index| self.pending.remove(index))
            }
            Reply::PlanProofPage { .. }
                if self.pending.front().is_some_and(|pending| {
                    matches!(pending.kind, Expected::RepairProof { .. })
                }) =>
            {
                None
            }
            Reply::PlanNodePreparationResult {
                request_id,
                context,
                plan_id,
                node_id,
                evidence_digest,
                ..
            } => {
                if !companion_protocol::valid_plan_node_preparation_result(&reply) {
                    return Ok(false);
                }
                let index = self.pending.iter().position(|p| p.context==*context && matches!(&p.kind, Expected::PrepareNode {request_id:r,plan_id:id,node_id:n,evidence_digest:d} if r==request_id && id==plan_id && n==node_id && d==evidence_digest));
                index.and_then(|i| self.pending.remove(i))
            }
            Reply::PlanReportRecoveryOffer { request_id, .. }
            | Reply::PlanReportRecoveryResult { request_id, .. } => {
                let matching = self.pending.iter().position(|pending| {
                    matches!(&pending.kind, Expected::ReportRecovery { request_id: expected, .. } if expected == request_id)
                });
                matching.and_then(|index| self.pending.remove(index))
            }
            Reply::PlanRecoveryOffer { request_id, .. }
            | Reply::PlanRecoveryResult { request_id, .. } => {
                let matching = self.pending.iter().position(|pending| {
                    matches!(&pending.kind, Expected::Recovery { request_id: expected, .. } if expected == request_id)
                });
                matching.and_then(|index| self.pending.remove(index))
            }
            _ => self.pending.pop_front(),
        };
        let Some(pending) = pending else {
            return Ok(false);
        };
        let matching = match (&pending.kind, &reply) {
            (
                Expected::PrepareNode {
                    request_id: r,
                    plan_id: id,
                    node_id: n,
                    evidence_digest: d,
                },
                Reply::PlanNodePreparationResult {
                    request_id,
                    context,
                    plan_id,
                    node_id,
                    evidence_digest,
                    ..
                },
            ) => {
                r == request_id
                    && id == plan_id
                    && n == node_id
                    && d == evidence_digest
                    && context == &pending.context
            }
            (
                Expected::ReportRecovery {
                    request_id: expected_request,
                    id: Some(id),
                    report_digest: Some(expected_digest),
                    action: PlanReportRecoveryAction::Export,
                },
                Reply::PlanReportRecoveryOffer {
                    request_id,
                    context,
                    plan_id,
                    report_digest,
                    code,
                },
            ) => {
                request_id == expected_request
                    && context == &pending.context
                    && id == plan_id
                    && report_digest == expected_digest
                    && companion_protocol::valid_transfer_code(code)
            }
            (
                Expected::ReportRecovery {
                    request_id: expected_request,
                    id,
                    action: expected,
                    ..
                },
                Reply::PlanReportRecoveryResult {
                    request_id,
                    context,
                    plan_id,
                    action,
                    ..
                },
            ) => {
                request_id == expected_request
                    && context == &pending.context
                    && expected == action
                    && match id {
                        Some(expected) => plan_id.as_ref() == Some(expected),
                        None => plan_id
                            .as_ref()
                            .is_none_or(|received| companion_protocol::identifier(received)),
                    }
            }
            (
                Expected::Recovery {
                    request_id: expected_request,
                    id: Some(id),
                    action: PlanRecoveryAction::Export,
                },
                Reply::PlanRecoveryOffer {
                    request_id,
                    context,
                    plan_id,
                    code,
                },
            ) => {
                request_id == expected_request
                    && context == &pending.context
                    && id == plan_id
                    && companion_protocol::valid_transfer_code(code)
            }
            (
                Expected::Recovery {
                    request_id: expected_request,
                    id,
                    action: expected,
                },
                Reply::PlanRecoveryResult {
                    request_id,
                    context,
                    plan_id,
                    action,
                    ..
                },
            ) => {
                request_id == expected_request
                    && context == &pending.context
                    && expected == action
                    && match id {
                        Some(expected) => plan_id.as_ref() == Some(expected),
                        None => plan_id
                            .as_ref()
                            .is_none_or(|received| companion_protocol::identifier(received)),
                    }
            }
            (
                Expected::ReportRelease {
                    id,
                    action: expected,
                },
                Reply::PlanReportReleaseResult {
                    context,
                    plan_id,
                    action,
                    ..
                },
            ) => context == &pending.context && id == plan_id && expected == action,
            (
                Expected::ReportRelease {
                    id,
                    action: PlanReportReleaseAction::Preview,
                },
                Reply::PlanReportReleaseReview {
                    context, plan_id, ..
                },
            ) => context == &pending.context && id == plan_id,
            (
                Expected::ReportChange {
                    id,
                    action: expected,
                },
                Reply::PlanReportChangeResult {
                    context,
                    plan_id,
                    action,
                    ..
                },
            ) => context == &pending.context && id == plan_id && expected == action,
            (
                Expected::ReportChange {
                    id,
                    action: PlanReportAction::PreviewRetention,
                },
                Reply::PlanReportRetentionReview {
                    context, plan_id, ..
                },
            ) => context == &pending.context && id == plan_id,
            (
                Expected::ReportCatalog { offset, digest },
                Reply::PlanReportCatalogPage {
                    context,
                    offset: received_offset,
                    catalog_digest,
                    ..
                },
            ) => {
                context == &pending.context
                    && offset == received_offset
                    && digest
                        .as_ref()
                        .is_none_or(|expected| expected == catalog_digest)
            }
            (
                Expected::Report { id, offset, digest },
                Reply::PlanReportPage {
                    context,
                    plan_id,
                    offset: received_offset,
                    digest: received_digest,
                    ..
                },
            ) => {
                context == &pending.context
                    && id == plan_id
                    && offset == received_offset
                    && digest
                        .as_ref()
                        .is_none_or(|expected| expected == received_digest)
            }
            (
                Expected::ReportCatalog { offset, .. },
                Reply::PlanReportResult {
                    context,
                    plan_id: None,
                    offset: received_offset,
                    ..
                },
            ) => context == &pending.context && offset == received_offset,
            (
                Expected::Report { id, offset, .. },
                Reply::PlanReportResult {
                    context,
                    plan_id: Some(plan_id),
                    offset: received_offset,
                    ..
                },
            ) => context == &pending.context && id == plan_id && offset == received_offset,
            (
                Expected::Catalog,
                Reply::PlanCatalog { context, .. } | Reply::PlanCatalogResult { context, .. },
            ) => context == &pending.context,
            (
                Expected::View(id),
                Reply::PlanView {
                    plan_id, context, ..
                },
            ) => id == plan_id && context == &pending.context,
            (
                Expected::RepairProof {
                    id,
                    digest,
                    offset,
                    snapshot,
                },
                Reply::PlanRepairProofPage {
                    plan_id,
                    context,
                    digest: received_digest,
                    offset: received_offset,
                    repair_snapshot,
                    ..
                },
            ) => {
                id == plan_id
                    && context == &pending.context
                    && digest == received_digest
                    && offset == received_offset
                    && snapshot
                        .as_ref()
                        .is_none_or(|expected| expected == repair_snapshot)
            }
            (
                Expected::Proof { id, digest, offset },
                Reply::PlanProofPage {
                    plan_id,
                    context,
                    digest: received_digest,
                    offset: received_offset,
                    ..
                },
            ) => {
                id == plan_id
                    && context == &pending.context
                    && digest == received_digest
                    && offset == received_offset
            }
            (
                Expected::Selection {
                    request_id,
                    plan_id,
                    node_id,
                    proposal_id,
                    proposal_digest,
                    evidence_digest,
                },
                Reply::PlanSelectionResult {
                    request_id: received_request,
                    context,
                    plan_id: received_plan,
                    node_id: received_node,
                    proposal_id: received_proposal,
                    proposal_digest: received_proposal_digest,
                    evidence_digest: received_evidence,
                    ..
                },
            ) => {
                request_id == received_request
                    && context == &pending.context
                    && plan_id == received_plan
                    && node_id == received_node
                    && proposal_id == received_proposal
                    && proposal_digest == received_proposal_digest
                    && evidence_digest == received_evidence
            }
            (
                Expected::Approval(selection),
                Reply::PlanApprovalResult {
                    context,
                    selection_id,
                    ..
                },
            ) => selection == selection_id && context == &pending.context,
            (
                Expected::Export { id, receiver },
                Reply::PlanTransferOffer {
                    context,
                    plan_id,
                    receiver: received,
                    ..
                },
            ) => context == &pending.context && id == plan_id && receiver == received,
            (
                Expected::Claim(code),
                Reply::PlanTransferResult {
                    context,
                    code: received,
                    ..
                },
            ) => context == &pending.context && code == received,
            (Expected::Create, Reply::PlanResult { plan_id, status }) => {
                plan_id.is_none()
                    || (plan_id
                        .as_ref()
                        .is_some_and(|id| companion_protocol::identifier(id))
                        && status == "plan_saved")
            }
            (
                Expected::View(id)
                | Expected::Result(id)
                | Expected::Proof { id, .. }
                | Expected::RepairProof { id, .. },
                Reply::PlanResult {
                    plan_id: Some(received),
                    ..
                },
            ) => id == received,
            _ => false,
        };
        if !enabled
            || !matching
            || pending.generation != self.generation
            || self.context.as_ref() != Some(&pending.context)
        {
            return Ok(false);
        }
        if self.replies.len() >= LIMIT {
            return Err(());
        }
        self.replies.push_back(reply);
        Ok(true)
    }
    pub fn take(&mut self) -> Option<Reply> {
        self.replies.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn context(project: &str) -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some(project.into()),
            revision: 7,
        }
    }
    fn create(context: ContextRef) -> Request {
        Request::PlanCreate {
            context,
            plan_json: "{}".into(),
        }
    }
    fn saved(id: &str) -> Reply {
        Reply::PlanResult {
            plan_id: Some(id.into()),
            status: "plan_saved".into(),
        }
    }
    #[test]
    fn preparation_tags_reject_wrong_tuple_without_consuming_the_exact_request() {
        let scope = context("project");
        let mut messages = PlanMessages::default();
        messages.context_changed(&scope);
        let request = Request::PlanPrepareNode {
            request_id: "prepare-request".into(),
            context: scope.clone(),
            plan_id: "plan".into(),
            node_id: "ready".into(),
            evidence_digest: "e".repeat(64),
        };
        messages.request(&request).unwrap();
        let response = Reply::PlanNodePreparationResult {
            request_id: "prepare-request".into(),
            context: scope.clone(),
            plan_id: "plan".into(),
            node_id: "ready".into(),
            evidence_digest: "e".repeat(64),
            status: "plan_node_prepared".into(),
            prepared: Some(companion_protocol::PreparedPlanNode {
                selection_id: "selection".into(),
                proposal_id: "proposal".into(),
                title: "Review this task".into(),
                goal: "Perform the reviewed intended work.".into(),
            }),
        };
        for wrong in 0..6 {
            let mut stale = response.clone();
            if let Reply::PlanNodePreparationResult {
                request_id,
                context,
                plan_id,
                node_id,
                evidence_digest,
                prepared,
                ..
            } = &mut stale
            {
                match wrong {
                    0 => *request_id = "other".into(),
                    1 => context.revision += 1,
                    2 => *plan_id = "other".into(),
                    3 => *node_id = "other".into(),
                    4 => *evidence_digest = "f".repeat(64),
                    _ => prepared.as_mut().unwrap().goal.clear(),
                }
            }
            assert!(!messages.observe(stale, true).unwrap());
            assert_eq!(messages.pending.len(), 1);
        }
        assert!(messages.observe(response.clone(), true).unwrap());
        assert!(matches!(
            messages.take(),
            Some(Reply::PlanNodePreparationResult { .. })
        ));
        messages.request(&request).unwrap();
        let mut next = scope;
        next.revision += 1;
        messages.context_changed(&next);
        assert!(!messages.observe(response, true).unwrap());
        assert!(messages.take().is_none());
    }

    fn report_recovery_request(scope: &ContextRef, action: PlanReportRecoveryAction) -> Request {
        match action {
            PlanReportRecoveryAction::Export => Request::PlanReportRecoveryExport {
                request_id: "report-request".into(),
                context: scope.clone(),
                plan_id: "plan-1".into(),
                report_digest: "a".repeat(64),
                catalog_digest: "b".repeat(64),
            },
            PlanReportRecoveryAction::Cancel => Request::PlanReportRecoveryCancel {
                request_id: "report-request".into(),
                context: scope.clone(),
                plan_id: "plan-1".into(),
                report_digest: "a".repeat(64),
                catalog_digest: "b".repeat(64),
            },
            PlanReportRecoveryAction::Claim => Request::PlanReportRecoveryClaim {
                request_id: "report-request".into(),
                context: scope.clone(),
                code: "a".repeat(32),
            },
        }
    }
    #[test]
    fn report_recovery_offers_match_request_plan_context_digest_and_kind() {
        let scope = context("alpha");
        for invalid in 0..5 {
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages
                .request(&report_recovery_request(
                    &scope,
                    PlanReportRecoveryAction::Export,
                ))
                .unwrap();
            let mut offer = Reply::PlanReportRecoveryOffer {
                request_id: "report-request".into(),
                context: scope.clone(),
                plan_id: "plan-1".into(),
                report_digest: "a".repeat(64),
                code: "b".repeat(32),
            };
            if let Reply::PlanReportRecoveryOffer {
                request_id,
                context,
                plan_id,
                report_digest,
                ..
            } = &mut offer
            {
                match invalid {
                    1 => *request_id = "unknown-request".into(),
                    2 => context.revision += 1,
                    3 => *plan_id = "other-plan".into(),
                    4 => *report_digest = "c".repeat(64),
                    _ => {}
                }
            }
            assert_eq!(messages.observe(offer, true).unwrap(), invalid == 0);
        }
        let mut messages = PlanMessages::default();
        messages.context_changed(&scope);
        messages
            .request(&report_recovery_request(
                &scope,
                PlanReportRecoveryAction::Cancel,
            ))
            .unwrap();
        assert!(!messages
            .observe(
                Reply::PlanReportRecoveryOffer {
                    request_id: "report-request".into(),
                    context: scope,
                    plan_id: "plan-1".into(),
                    report_digest: "a".repeat(64),
                    code: "b".repeat(32)
                },
                true
            )
            .unwrap());
    }
    #[test]
    fn report_recovery_reordered_replies_preserve_unknown_and_distinct_pending_requests() {
        let scope = context("alpha");
        let mut messages = PlanMessages::default();
        messages.context_changed(&scope);
        messages
            .request(&report_recovery_request(
                &scope,
                PlanReportRecoveryAction::Claim,
            ))
            .unwrap();
        let mut second = report_recovery_request(&scope, PlanReportRecoveryAction::Claim);
        if let Request::PlanReportRecoveryClaim { request_id, .. } = &mut second {
            *request_id = "second-request".into();
        }
        messages.request(&second).unwrap();
        let mut reply = Reply::PlanReportRecoveryResult {
            request_id: "unknown-request".into(),
            context: scope.clone(),
            plan_id: Some("plan-1".into()),
            action: PlanReportRecoveryAction::Claim,
            status: "claimed".into(),
        };
        assert!(!messages.observe(reply.clone(), true).unwrap());
        if let Reply::PlanReportRecoveryResult { request_id, .. } = &mut reply {
            *request_id = "second-request".into();
        }
        assert!(messages.observe(reply.clone(), true).unwrap());
        assert_eq!(messages.take(), Some(reply.clone()));
        if let Reply::PlanReportRecoveryResult { request_id, .. } = &mut reply {
            *request_id = "report-request".into();
        }
        assert!(messages.observe(reply.clone(), true).unwrap());
        assert_eq!(messages.take(), Some(reply));
        let mut active = recovery_request(&scope, PlanRecoveryAction::Claim);
        if let Request::PlanRecoveryClaim { request_id, .. } = &mut active {
            *request_id = "report-request".into();
        }
        messages.request(&active).unwrap();
        assert!(!messages
            .observe(
                Reply::PlanReportRecoveryResult {
                    request_id: "report-request".into(),
                    context: scope.clone(),
                    plan_id: None,
                    action: PlanReportRecoveryAction::Claim,
                    status: "unavailable".into()
                },
                true
            )
            .unwrap());
        assert!(messages
            .observe(
                Reply::PlanRecoveryResult {
                    request_id: "report-request".into(),
                    context: scope,
                    plan_id: None,
                    action: PlanRecoveryAction::Claim,
                    status: "unavailable".into()
                },
                true
            )
            .unwrap());
    }
    #[test]
    fn report_recovery_rejects_wrong_actions_and_context_aba() {
        let scope = context("alpha");
        for action in [
            PlanReportRecoveryAction::Export,
            PlanReportRecoveryAction::Cancel,
            PlanReportRecoveryAction::Claim,
        ] {
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages
                .request(&report_recovery_request(&scope, action))
                .unwrap();
            let mut result = Reply::PlanReportRecoveryResult {
                request_id: "report-request".into(),
                context: scope.clone(),
                plan_id: Some("plan-1".into()),
                action,
                status: "status".into(),
            };
            if let Reply::PlanReportRecoveryResult {
                action: received, ..
            } = &mut result
            {
                *received = if action == PlanReportRecoveryAction::Claim {
                    PlanReportRecoveryAction::Cancel
                } else {
                    PlanReportRecoveryAction::Claim
                };
            }
            assert!(!messages.observe(result.clone(), true).unwrap());
            messages
                .request(&report_recovery_request(&scope, action))
                .unwrap();
            messages.context_changed(&context("beta"));
            messages.context_changed(&scope);
            if let Reply::PlanReportRecoveryResult {
                action: received, ..
            } = &mut result
            {
                *received = action;
            }
            assert!(!messages.observe(result, true).unwrap());
        }
    }

    fn recovery_request(scope: &ContextRef, action: PlanRecoveryAction) -> Request {
        match action {
            PlanRecoveryAction::Export => Request::PlanRecoveryExport {
                request_id: "recovery-request".into(),
                context: scope.clone(),
                plan_id: "plan-1".into(),
                evidence_digest: "a".repeat(64),
            },
            PlanRecoveryAction::Cancel => Request::PlanRecoveryCancel {
                request_id: "recovery-request".into(),
                context: scope.clone(),
                plan_id: "plan-1".into(),
                evidence_digest: "a".repeat(64),
            },
            PlanRecoveryAction::Claim => Request::PlanRecoveryClaim {
                request_id: "recovery-request".into(),
                context: scope.clone(),
                code: "a".repeat(32),
            },
        }
    }
    #[test]
    fn recovery_replies_require_exact_pending_action_context_and_known_plan() {
        let scope = context("alpha");
        for action in [
            PlanRecoveryAction::Export,
            PlanRecoveryAction::Cancel,
            PlanRecoveryAction::Claim,
        ] {
            for invalid in 0..4 {
                let mut messages = PlanMessages::default();
                messages.context_changed(&scope);
                messages.request(&recovery_request(&scope, action)).unwrap();
                let mut reply = Reply::PlanRecoveryResult {
                    request_id: "recovery-request".into(),
                    context: scope.clone(),
                    plan_id: Some("plan-1".into()),
                    action,
                    status: "status".into(),
                };
                if let Reply::PlanRecoveryResult {
                    context,
                    plan_id,
                    action: received,
                    ..
                } = &mut reply
                {
                    match invalid {
                        1 => context.revision += 1,
                        2 => *plan_id = Some("bad plan".into()),
                        3 => {
                            *received = if action == PlanRecoveryAction::Claim {
                                PlanRecoveryAction::Export
                            } else {
                                PlanRecoveryAction::Claim
                            }
                        }
                        _ => {}
                    }
                }
                assert_eq!(messages.observe(reply, true).unwrap(), invalid == 0);
            }
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages.request(&recovery_request(&scope, action)).unwrap();
            messages.context_changed(&context("beta"));
            messages.context_changed(&scope);
            assert!(!messages
                .observe(
                    Reply::PlanRecoveryResult {
                        request_id: "recovery-request".into(),
                        context: scope.clone(),
                        plan_id: Some("plan-1".into()),
                        action,
                        status: "stale".into()
                    },
                    true
                )
                .unwrap());
            messages.request(&recovery_request(&scope, action)).unwrap();
            assert!(!messages.observe(saved("plan-1"), true).unwrap());
        }
    }
    #[test]
    fn recovery_reply_request_ids_preserve_fresh_pending_requests() {
        let scope = context("alpha");
        let mut messages = PlanMessages::default();
        messages.context_changed(&scope);
        messages
            .request(&recovery_request(&scope, PlanRecoveryAction::Export))
            .unwrap();
        let mut next = recovery_request(&scope, PlanRecoveryAction::Export);
        if let Request::PlanRecoveryExport { request_id, .. } = &mut next {
            *request_id = "fresh-request".into();
        }
        messages.request(&next).unwrap();
        let mut reply = Reply::PlanRecoveryOffer {
            request_id: "unknown-request".into(),
            context: scope,
            plan_id: "plan-1".into(),
            code: "a".repeat(32),
        };
        assert!(!messages.observe(reply.clone(), true).unwrap());
        if let Reply::PlanRecoveryOffer { request_id, .. } = &mut reply {
            *request_id = "fresh-request".into();
        }
        assert!(messages.observe(reply.clone(), true).unwrap());
        assert_eq!(messages.take(), Some(reply));
        assert_eq!(messages.pending.len(), 1);
    }

    #[test]
    fn recovery_offers_are_export_only_and_codes_are_validated() {
        let scope = context("alpha");
        for action in [
            PlanRecoveryAction::Export,
            PlanRecoveryAction::Cancel,
            PlanRecoveryAction::Claim,
        ] {
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages.request(&recovery_request(&scope, action)).unwrap();
            let offer = Reply::PlanRecoveryOffer {
                request_id: "recovery-request".into(),
                context: scope.clone(),
                plan_id: "plan-1".into(),
                code: "a".repeat(32),
            };
            assert!(PlanMessages::is_reply(&offer));
            assert_eq!(
                messages.observe(offer, true).unwrap(),
                action == PlanRecoveryAction::Export
            );
        }
        for code in ["A".repeat(32), "a".repeat(31)] {
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages
                .request(&recovery_request(&scope, PlanRecoveryAction::Export))
                .unwrap();
            assert!(!messages
                .observe(
                    Reply::PlanRecoveryOffer {
                        request_id: "recovery-request".into(),
                        context: scope.clone(),
                        plan_id: "plan-1".into(),
                        code
                    },
                    true
                )
                .unwrap());
        }
        let mut messages = PlanMessages::default();
        messages.context_changed(&scope);
        messages
            .request(&recovery_request(&scope, PlanRecoveryAction::Claim))
            .unwrap();
        assert!(messages
            .observe(
                Reply::PlanRecoveryResult {
                    request_id: "recovery-request".into(),
                    context: scope,
                    plan_id: None,
                    action: PlanRecoveryAction::Claim,
                    status: "missing".into()
                },
                true
            )
            .unwrap());
    }

    fn release_request(scope: &ContextRef, action: PlanReportReleaseAction) -> Request {
        match action {
            PlanReportReleaseAction::Preview => Request::PlanReportReleasePreview {
                context: scope.clone(),
                plan_id: "plan-1".into(),
            },
            PlanReportReleaseAction::Release => Request::PlanReportRelease {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                release_digest: "a".repeat(64),
            },
        }
    }
    #[test]
    fn report_release_results_and_previews_match_the_requested_action_and_scope() {
        let scope = context("alpha");
        for action in [
            PlanReportReleaseAction::Preview,
            PlanReportReleaseAction::Release,
        ] {
            for invalid in 0..4 {
                let mut messages = PlanMessages::default();
                messages.context_changed(&scope);
                messages.request(&release_request(&scope, action)).unwrap();
                let mut reply = Reply::PlanReportReleaseResult {
                    context: scope.clone(),
                    plan_id: "plan-1".into(),
                    action,
                    status: "status".into(),
                };
                if let Reply::PlanReportReleaseResult {
                    context,
                    plan_id,
                    action: received,
                    ..
                } = &mut reply
                {
                    match invalid {
                        1 => context.revision += 1,
                        2 => *plan_id = "another-plan".into(),
                        3 => {
                            *received = if action == PlanReportReleaseAction::Preview {
                                PlanReportReleaseAction::Release
                            } else {
                                PlanReportReleaseAction::Preview
                            }
                        }
                        _ => {}
                    }
                }
                assert_eq!(messages.observe(reply, true).unwrap(), invalid == 0);
            }
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages.request(&release_request(&scope, action)).unwrap();
            let preview = Reply::PlanReportReleaseReview {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                report_digest: "a".repeat(64),
                release_digest: "b".repeat(64),
            };
            assert_eq!(
                messages.observe(preview, true).unwrap(),
                action == PlanReportReleaseAction::Preview
            );
            messages.request(&release_request(&scope, action)).unwrap();
            messages.withdrawn();
            messages.context_changed(&scope);
            assert!(!messages
                .observe(
                    Reply::PlanReportReleaseResult {
                        context: scope.clone(),
                        plan_id: "plan-1".into(),
                        action,
                        status: "released".into()
                    },
                    true
                )
                .unwrap());
        }
    }
    #[test]
    fn report_release_notice_preserves_pending_tags_and_rejects_other_contexts() {
        let scope = context("alpha");
        let mut messages = PlanMessages::default();
        messages.context_changed(&scope);
        messages
            .request(&release_request(&scope, PlanReportReleaseAction::Release))
            .unwrap();
        let notice = Reply::RetainedPlanReportReleased {
            context: scope.clone(),
            plan_id: "plan-1".into(),
            report_digest: "a".repeat(64),
        };
        assert!(PlanMessages::is_reply(&notice));
        for invalid in 0..3 {
            let mut wrong = notice.clone();
            if let Reply::RetainedPlanReportReleased {
                context,
                plan_id,
                report_digest,
            } = &mut wrong
            {
                match invalid {
                    0 => context.project_id = Some("beta".into()),
                    1 => *plan_id = "bad plan".into(),
                    _ => *report_digest = "A".repeat(64),
                }
            }
            assert!(!messages.observe(wrong, true).unwrap());
        }
        assert!(!messages.observe(notice.clone(), false).unwrap());
        assert!(messages.observe(notice.clone(), true).unwrap());
        assert_eq!(messages.take(), Some(notice));
        let result = Reply::PlanReportReleaseResult {
            context: scope,
            plan_id: "plan-1".into(),
            action: PlanReportReleaseAction::Release,
            status: "released".into(),
        };
        assert!(messages.observe(result.clone(), true).unwrap());
        assert_eq!(messages.take(), Some(result));
    }

    fn report_change_request(scope: &ContextRef, action: PlanReportAction) -> Request {
        match action {
            PlanReportAction::Seal => Request::PlanReportSeal {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                evidence_digest: "a".repeat(64),
            },
            PlanReportAction::PreviewRetention => Request::PlanReportRetentionPreview {
                context: scope.clone(),
                plan_id: "plan-1".into(),
            },
            PlanReportAction::RetireRetaining => Request::PlanRetireRetainingReport {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                retention_digest: "a".repeat(64),
            },
        }
    }
    #[test]
    fn report_changes_require_exact_action_scope_and_plan() {
        let scope = context("alpha");
        for action in [
            PlanReportAction::Seal,
            PlanReportAction::PreviewRetention,
            PlanReportAction::RetireRetaining,
        ] {
            for invalid in 0..4 {
                let mut messages = PlanMessages::default();
                messages.context_changed(&scope);
                messages
                    .request(&report_change_request(&scope, action))
                    .unwrap();
                let mut reply = Reply::PlanReportChangeResult {
                    context: scope.clone(),
                    plan_id: "plan-1".into(),
                    action,
                    status: "outcome".into(),
                };
                if let Reply::PlanReportChangeResult {
                    context,
                    plan_id,
                    action: received,
                    ..
                } = &mut reply
                {
                    match invalid {
                        1 => context.revision += 1,
                        2 => *plan_id = "plan-other".into(),
                        3 => {
                            *received = if action == PlanReportAction::Seal {
                                PlanReportAction::RetireRetaining
                            } else {
                                PlanReportAction::Seal
                            }
                        }
                        _ => {}
                    }
                }
                assert!(PlanMessages::is_reply(&reply));
                assert_eq!(messages.observe(reply.clone(), true).unwrap(), invalid == 0);
                assert_eq!(messages.take(), (invalid == 0).then_some(reply));
            }
        }
    }
    #[test]
    fn retention_review_is_only_delivered_to_its_explicit_preview_generation() {
        let scope = context("alpha");
        for action in [
            PlanReportAction::Seal,
            PlanReportAction::PreviewRetention,
            PlanReportAction::RetireRetaining,
        ] {
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages
                .request(&report_change_request(&scope, action))
                .unwrap();
            let review = Reply::PlanReportRetentionReview {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                report_digest: "a".repeat(64),
                retention_digest: "b".repeat(64),
                retirement_digest: "c".repeat(64),
            };
            assert_eq!(
                messages.observe(review.clone(), true).unwrap(),
                action == PlanReportAction::PreviewRetention
            );
            messages
                .request(&report_change_request(&scope, action))
                .unwrap();
            messages.context_changed(&context("beta"));
            messages.context_changed(&scope);
            assert!(!messages.observe(review, true).unwrap());
            messages
                .request(&report_change_request(&scope, action))
                .unwrap();
            assert!(!messages.observe(saved("plan-1"), true).unwrap());
        }
    }

    fn report_request(scope: &ContextRef, catalog: bool, offset: u32) -> Request {
        if catalog {
            Request::PlanReportCatalog {
                context: scope.clone(),
                offset,
                catalog_digest: (offset != 0).then(|| "a".repeat(64)),
            }
        } else {
            Request::PlanReportRead {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                offset,
                report_digest: (offset != 0).then(|| "a".repeat(64)),
            }
        }
    }
    fn report_page(scope: &ContextRef, catalog: bool, offset: u32) -> Reply {
        if catalog {
            Reply::PlanReportCatalogPage {
                context: scope.clone(),
                offset,
                catalog_digest: "a".repeat(64),
                reports: vec![],
                next_offset: None,
            }
        } else {
            Reply::PlanReportPage {
                context: scope.clone(),
                plan_id: "plan-1".into(),
                offset,
                digest: "a".repeat(64),
                data: "{}".into(),
                next_offset: None,
            }
        }
    }
    #[test]
    fn report_pages_match_scope_request_offset_and_pinned_digest() {
        let scope = context("alpha");
        for catalog in [true, false] {
            for invalid in 0..4 {
                let mut messages = PlanMessages::default();
                messages.context_changed(&scope);
                messages
                    .request(&report_request(&scope, catalog, 8))
                    .unwrap();
                let mut reply = report_page(&scope, catalog, 8);
                match &mut reply {
                    Reply::PlanReportCatalogPage {
                        context,
                        offset,
                        catalog_digest,
                        ..
                    } => match invalid {
                        1 => context.revision += 1,
                        2 => *offset = 16,
                        3 => *catalog_digest = "b".repeat(64),
                        _ => {}
                    },
                    Reply::PlanReportPage {
                        context,
                        offset,
                        digest,
                        ..
                    } => match invalid {
                        1 => context.revision += 1,
                        2 => *offset = 16,
                        3 => *digest = "b".repeat(64),
                        _ => {}
                    },
                    _ => unreachable!(),
                }
                assert!(PlanMessages::is_reply(&reply));
                assert_eq!(messages.observe(reply.clone(), true).unwrap(), invalid == 0);
                assert_eq!(messages.take(), (invalid == 0).then_some(reply));
            }
        }
    }
    #[test]
    fn report_failures_require_scoped_kind_identity_and_offset() {
        let scope = context("alpha");
        for catalog in [true, false] {
            for invalid in 0..4 {
                let mut messages = PlanMessages::default();
                messages.context_changed(&scope);
                messages
                    .request(&report_request(&scope, catalog, 8))
                    .unwrap();
                let mut reply = Reply::PlanReportResult {
                    context: scope.clone(),
                    plan_id: (!catalog).then(|| "plan-1".into()),
                    offset: 8,
                    status: "plan_report_unreadable".into(),
                };
                if let Reply::PlanReportResult {
                    context,
                    plan_id,
                    offset,
                    ..
                } = &mut reply
                {
                    match invalid {
                        1 => context.pane_id = "other-pane".into(),
                        2 => *offset = 0,
                        3 => *plan_id = if catalog { Some("plan-1".into()) } else { None },
                        _ => {}
                    }
                }
                assert_eq!(messages.observe(reply, true).unwrap(), invalid == 0);
            }
        }
    }
    #[test]
    fn report_pages_cannot_cross_context_aba_withdrawal_or_legacy_failure() {
        let scope = context("alpha");
        for catalog in [true, false] {
            let mut messages = PlanMessages::default();
            messages.context_changed(&scope);
            messages
                .request(&report_request(&scope, catalog, 0))
                .unwrap();
            messages.context_changed(&context("beta"));
            messages.context_changed(&scope);
            assert!(!messages
                .observe(report_page(&scope, catalog, 0), true)
                .unwrap());
            messages
                .request(&report_request(&scope, catalog, 0))
                .unwrap();
            messages.withdrawn();
            messages.context_changed(&scope);
            assert!(!messages
                .observe(report_page(&scope, catalog, 0), true)
                .unwrap());
            messages
                .request(&report_request(&scope, catalog, 0))
                .unwrap();
            assert!(!messages
                .observe(
                    Reply::PlanResult {
                        plan_id: (!catalog).then(|| "plan-1".into()),
                        status: "legacy failure".into()
                    },
                    true
                )
                .unwrap());
            assert!(messages.take().is_none());
            messages
                .request(&report_request(&scope, catalog, 0))
                .unwrap();
            assert!(!messages
                .observe(report_page(&scope, catalog, 0), false)
                .unwrap());
            assert!(messages.take().is_none());
        }
    }

    #[test]
    fn late_creation_result_cannot_enter_a_new_work_card_context() {
        let mut queue = PlanMessages::default();
        let old = context("old");
        let new = context("new");
        queue.context_changed(&old);
        queue.request(&create(old)).unwrap();
        queue.context_changed(&new);
        queue.request(&create(new)).unwrap();
        queue.observe(saved("plan-old"), true).unwrap();
        assert!(queue.take().is_none());
        queue.observe(saved("plan-new"), true).unwrap();
        assert_eq!(queue.take(), Some(saved("plan-new")));
    }
    #[test]
    fn withdrawal_discards_late_results_and_disconnect_clears_tags() {
        let mut queue = PlanMessages::default();
        let context = context("project");
        queue.context_changed(&context);
        queue.request(&create(context.clone())).unwrap();
        queue.withdrawn();
        queue.context_changed(&context);
        queue.request(&create(context.clone())).unwrap();
        queue
            .observe(saved("plan-before-withdrawal"), true)
            .unwrap();
        assert!(queue.take().is_none());
        queue.observe(saved("plan-after-withdrawal"), true).unwrap();
        assert!(queue.take().is_some());
        queue.request(&create(context.clone())).unwrap();
        queue.disconnected();
        queue.context_changed(&context);
        queue.request(&create(context)).unwrap();
        queue.observe(saved("plan-new-connection"), true).unwrap();
        assert!(queue.take().is_some());
    }
    #[test]
    fn transfer_push_does_not_consume_pending_request_fifo() {
        let mut queue = PlanMessages::default();
        let context = context("project");
        queue.context_changed(&context);
        queue
            .request(&Request::PlanCatalog {
                context: context.clone(),
            })
            .unwrap();
        let mut receiver = context.clone();
        receiver.host_id = "receiver".into();
        let moved = Reply::PlanControlTransferred {
            context: context.clone(),
            plan_id: "plan".into(),
            receiver,
        };
        assert!(queue.observe(moved.clone(), true).unwrap());
        assert_eq!(queue.take(), Some(moved));
        assert_eq!(queue.pending.len(), 1);
        let reply = Reply::PlanCatalog {
            context: context.clone(),
            plans: vec![],
        };
        assert!(queue.observe(reply.clone(), true).unwrap());
        assert_eq!(queue.take(), Some(reply));
        queue.withdrawn();
        let mut receiver = context.clone();
        receiver.host_id = "receiver".into();
        assert!(!queue
            .observe(
                Reply::PlanControlTransferred {
                    context,
                    plan_id: "plan".into(),
                    receiver
                },
                true
            )
            .unwrap());
    }

    #[test]
    fn typed_selection_and_approval_replies_keep_exact_source_and_request_identity() {
        let mut queue = PlanMessages::default();
        let context = context("project");
        queue.context_changed(&context);
        let request = Request::PlanSelectReviewed {
            request_id: "request".into(),
            context: context.clone(),
            plan_id: "plan".into(),
            node_id: "node".into(),
            proposal_id: "proposal".into(),
            proposal_digest: "a".repeat(64),
            evidence_digest: "b".repeat(64),
        };
        let reply = Reply::PlanSelectionResult {
            request_id: "request".into(),
            context: context.clone(),
            plan_id: "plan".into(),
            node_id: "node".into(),
            proposal_id: "proposal".into(),
            proposal_digest: "a".repeat(64),
            evidence_digest: "b".repeat(64),
            selection_id: Some("selection".into()),
            status: "plan_node_selected".into(),
        };
        queue.request(&request).unwrap();
        let mut wrong = reply.clone();
        if let Reply::PlanSelectionResult { node_id, .. } = &mut wrong {
            *node_id = "other".into();
        }
        assert!(!queue.observe(wrong, true).unwrap());
        assert!(queue.take().is_none());
        queue.request(&request).unwrap();
        assert!(queue.observe(reply.clone(), true).unwrap());
        assert_eq!(queue.take(), Some(reply));
        queue
            .request(&Request::PlanApproveSelected {
                context: context.clone(),
                selection_id: "selection".into(),
            })
            .unwrap();
        let wrong = Reply::PlanApprovalResult {
            context,
            selection_id: "old-selection".into(),
            proposal_id: Some("proposal".into()),
            status: "handoff_sent".into(),
        };
        assert!(!queue.observe(wrong, true).unwrap());
        assert!(queue.take().is_none());
    }

    #[test]
    fn context_revision_and_queue_capacity_are_bounded() {
        let mut queue = PlanMessages::default();
        let context = context("project");
        queue.context_changed(&context);
        for _ in 0..LIMIT {
            queue.request(&create(context.clone())).unwrap();
        }
        assert!(queue.request(&create(context.clone())).is_err());
        for index in 0..LIMIT {
            queue
                .observe(saved(&format!("plan-{index}")), true)
                .unwrap();
        }
        queue.request(&create(context.clone())).unwrap();
        assert!(queue.observe(saved("plan-overflow"), true).is_err());
        queue.disconnected();
        assert!(queue.take().is_none());
        queue.context_changed(&context);
        queue
            .request(&Request::PlanCatalog {
                context: context.clone(),
            })
            .unwrap();
        let mut stale = context;
        stale.revision -= 1;
        queue
            .observe(
                Reply::PlanCatalog {
                    context: stale,
                    plans: vec![],
                },
                true,
            )
            .unwrap();
        assert!(queue.take().is_none());
    }
    #[test]
    fn repair_proof_pages_match_route_snapshot_context_and_pending_generation() {
        let mut queue = PlanMessages::default();
        let ctx = context("source");
        queue.context_changed(&ctx);
        let request = Request::PlanRepairProofRead {
            context: ctx.clone(),
            plan_id: "plan".into(),
            digest: "a".repeat(64),
            offset: 8,
            repair_snapshot: Some("b".repeat(64)),
        };
        queue.request(&request).unwrap();
        let reply = Reply::PlanRepairProofPage {
            context: ctx.clone(),
            plan_id: "plan".into(),
            digest: "a".repeat(64),
            offset: 8,
            nodes: vec![],
            next_offset: None,
            repair_snapshot: "b".repeat(64),
            repair_failures: vec![],
            prepared_goal_checks: None,
        };
        let mut wrong = reply.clone();
        if let Reply::PlanRepairProofPage {
            repair_snapshot, ..
        } = &mut wrong
        {
            *repair_snapshot = "c".repeat(64);
        }
        assert!(!queue.observe(wrong, true).unwrap());
        assert!(!queue
            .observe(
                Reply::PlanProofPage {
                    context: ctx.clone(),
                    plan_id: "plan".into(),
                    digest: "a".repeat(64),
                    offset: 8,
                    nodes: vec![],
                    next_offset: None,
                    prepared_goal_checks: None
                },
                true
            )
            .unwrap());
        assert!(queue.observe(reply.clone(), true).unwrap());
        assert!(queue.take().is_some());
        queue.request(&request).unwrap();
        assert!(queue
            .observe(
                Reply::PlanResult {
                    plan_id: Some("plan".into()),
                    status: "plan_repair_evidence_stale".into()
                },
                true
            )
            .unwrap());
        assert!(matches!(queue.take(), Some(Reply::PlanResult { .. })));
        assert!(
            !queue.observe(reply.clone(), true).unwrap(),
            "stale result consumes the request"
        );
        queue.request(&request).unwrap();
        queue.withdrawn();
        assert!(!queue.observe(reply, true).unwrap());
    }

    #[test]
    fn repair_result_is_bound_to_original_work_card_generation() {
        let mut queue = PlanMessages::default();
        let source = context("source");
        queue.context_changed(&source);
        let request = Request::PlanRepairPropose {
            context: source.clone(),
            plan_id: "plan".into(),
            node_id: "verify".into(),
            evidence_digest: "a".repeat(64),
        };
        queue.request(&request).unwrap();
        queue.context_changed(&context("destination"));
        assert!(!queue
            .observe(
                Reply::PlanResult {
                    plan_id: Some("plan".into()),
                    status: "plan_repair_proposed".into()
                },
                true
            )
            .unwrap());
        assert!(queue.take().is_none());
        queue.context_changed(&source);
        queue.request(&request).unwrap();
        assert!(queue
            .observe(
                Reply::PlanResult {
                    plan_id: Some("plan".into()),
                    status: "plan_repair_proposed".into()
                },
                true
            )
            .unwrap());
        assert!(
            matches!(queue.take(),Some(Reply::PlanResult { status, .. }) if status=="plan_repair_proposed")
        );
        queue.request(&request).unwrap();
        queue.disconnected();
        assert!(!queue
            .observe(
                Reply::PlanResult {
                    plan_id: Some("plan".into()),
                    status: "plan_repair_proposed".into()
                },
                true
            )
            .unwrap());
    }
}
