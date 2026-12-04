//! Review-first plan controller shared by local operators and existing hosts.
//! Observed identity, context and digest are retained unchanged until explicit
//! confirmation. This controller creates only read/proof/retirement requests.
use companion_protocol::{
    identifier, valid_context, ContextRef, PlanNodeView, PlanRepairFailure, PreparedGoalCheck,
    Reply, Request,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanReviewError {
    InvalidSelection,
    UnexpectedEvidence,
    NoReview,
    NotRetirable,
    ConfirmationMismatch,
    Server(String),
}
impl fmt::Display for PlanReviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSelection => f.write_str("invalid plan identity or project context"),
            Self::UnexpectedEvidence => {
                f.write_str("plan evidence changed or is incomplete; review again")
            }
            Self::NoReview => f.write_str("review the exact plan before confirming retirement"),
            Self::NotRetirable => f.write_str("this plan has unresolved owner evidence"),
            Self::ConfirmationMismatch => {
                f.write_str("confirmation does not match the observed retirement digest")
            }
            Self::Server(status) => write!(f, "plan service returned {status}"),
        }
    }
}
impl std::error::Error for PlanReviewError {}

#[derive(Clone, Debug)]
pub struct ReviewedPlan {
    plan_id: String,
    context: ContextRef,
    graph: Value,
    nodes: Vec<PlanNodeView>,
    prepared_goal_checks: Vec<PreparedGoalCheck>,
    repair_failures: Option<Vec<PlanRepairFailure>>,
    repair_snapshot: Option<String>,
    digest: Option<String>,
    evidence_digest: String,
}
impl ReviewedPlan {
    pub fn plan_id(&self) -> &str {
        &self.plan_id
    }
    pub fn graph(&self) -> &Value {
        &self.graph
    }
    pub fn retirement_digest(&self) -> Option<&str> {
        self.digest.as_deref()
    }
    pub fn evidence_digest(&self) -> &str {
        &self.evidence_digest
    }
    pub fn context(&self) -> &ContextRef {
        &self.context
    }
    pub fn prepared_goal_checks(&self) -> &[PreparedGoalCheck] {
        &self.prepared_goal_checks
    }
    pub fn repair_failures(&self) -> Option<&[PlanRepairFailure]> {
        self.repair_failures.as_deref()
    }
    pub fn nodes(&self) -> &[PlanNodeView] {
        &self.nodes
    }

    /// Display exact selected context, graph and bounded owner proof as data.
    pub fn render(&self) -> String {
        let value = serde_json::json!({"plan_id": self.plan_id, "context": self.context,
            "plan": self.graph, "nodes": self.nodes, "retirement_digest": self.digest, "evidence_digest": self.evidence_digest});
        crate::terminal_safe_json(&value)
    }
}

#[derive(Default)]
pub struct PlanController {
    prepared_goal_evidence_enabled: bool,
    repair_evidence_enabled: bool,
    expected: Option<(String, ContextRef)>,
    collecting: Option<ReviewedPlan>,
    next_offset: Option<u32>,
    reviewed: Option<ReviewedPlan>,
}
fn digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
fn proof_valid(node: &PlanNodeView, context: &ContextRef, require_terminal: bool) -> bool {
    let Some(operation) = &node.operation_id else {
        return node.proof.is_none() && matches!(node.state.as_str(), "ready" | "blocked");
    };
    let Some(proof) = &node.proof else {
        return !require_terminal && node.state == "unknown";
    };
    if !identifier(operation)
        || proof
            .task_id
            .as_deref()
            .is_some_and(|task| !identifier(task))
        || !valid_context(&proof.origin)
        || proof.origin.project_id != context.project_id
        || (context.project_id.is_none()
            && (proof.origin.host_id != context.host_id || proof.origin.pane_id != context.pane_id))
        || (require_terminal
            && !matches!(node.state.as_str(), "completed" | "failed" | "cancelled"))
    {
        return false;
    }
    if proof.receipt.as_ref().is_some_and(|receipt| {
        receipt.executor != proof.origin.host_id
            || proof
                .task_id
                .as_ref()
                .is_some_and(|task| receipt.reference != *task)
    }) {
        return false;
    }
    match node.state.as_str() {
        "completed" => {
            proof.owner_state == "succeeded"
                && proof.task_id.is_some()
                && proof
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.verified)
        }
        "failed" => proof.owner_state == "failed" && proof.receipt.is_some(),
        "cancelled" => proof.owner_state == "cancelled",
        "in_flight" if !require_terminal => {
            matches!(proof.owner_state.as_str(), "dispatched" | "running")
        }
        "unknown" if !require_terminal => matches!(
            proof.owner_state.as_str(),
            "proposed"
                | "authorized"
                | "dispatched"
                | "running"
                | "unknown"
                | "succeeded"
                | "failed"
                | "cancelled"
        ),
        _ => false,
    }
}
impl PlanController {
    pub fn set_repair_evidence_enabled(&mut self, enabled: bool) {
        if self.repair_evidence_enabled != enabled {
            *self = Self {
                prepared_goal_evidence_enabled: self.prepared_goal_evidence_enabled,
                repair_evidence_enabled: enabled,
                ..Self::default()
            };
        }
        self.repair_evidence_enabled = enabled;
    }

    /// Enable only for a peer that negotiated the additive proof-page extension.
    /// Legacy/CLI controllers keep their original None-only wire path.
    pub fn set_prepared_goal_evidence_enabled(&mut self, enabled: bool) {
        if self.prepared_goal_evidence_enabled != enabled {
            *self = Self {
                prepared_goal_evidence_enabled: enabled,
                repair_evidence_enabled: self.repair_evidence_enabled,
                ..Self::default()
            };
        }
    }

    pub fn catalog_request(context: ContextRef) -> Result<Request, PlanReviewError> {
        if !valid_context(&context) {
            return Err(PlanReviewError::InvalidSelection);
        }
        Ok(Request::PlanCatalog { context })
    }

    /// Accept only this exact current context, including its observed revision.
    pub fn catalog_entries<'a>(
        reply: &'a Reply,
        context: &ContextRef,
    ) -> Result<Option<&'a [companion_protocol::PlanCatalogEntry]>, PlanReviewError> {
        match reply {
            Reply::PlanCatalog {
                context: received,
                plans,
            } => {
                if received != context || plans.len() > 16 {
                    return Err(PlanReviewError::UnexpectedEvidence);
                }
                let mut ids = BTreeSet::new();
                for plan in plans {
                    let control = plan.control.as_ref().unwrap_or(&plan.origin);
                    if !identifier(&plan.plan_id)
                        || !ids.insert(&plan.plan_id)
                        || plan.label.len() > 480
                        || !valid_context(&plan.origin)
                        || !valid_context(control)
                        || control.host_id != context.host_id
                        || control.pane_id != context.pane_id
                        || control.project_id != context.project_id
                        || plan.origin.project_id != context.project_id
                        || plan.node_count == 0
                        || plan.node_count > 32
                        || !matches!(
                            plan.state.as_str(),
                            "unstarted"
                                | "ready"
                                | "blocked"
                                | "in_flight"
                                | "completed"
                                | "failed"
                                | "cancelled"
                                | "unknown"
                        )
                    {
                        return Err(PlanReviewError::UnexpectedEvidence);
                    }
                    if let Some(counts) = &plan.counts {
                        let total = [
                            counts.ready,
                            counts.blocked,
                            counts.in_flight,
                            counts.completed,
                            counts.failed,
                            counts.cancelled,
                            counts.unknown,
                        ]
                        .into_iter()
                        .map(u64::from)
                        .sum::<u64>();
                        if total != u64::from(plan.node_count) {
                            return Err(PlanReviewError::UnexpectedEvidence);
                        }
                    } else if plan.state != "unknown" || plan.retirable {
                        return Err(PlanReviewError::UnexpectedEvidence);
                    }
                }
                Ok(Some(plans))
            }
            Reply::PlanCatalogResult {
                context: received,
                status,
            } if received == context => Err(PlanReviewError::Server(status.clone())),
            Reply::PlanCatalogResult { .. } => Err(PlanReviewError::UnexpectedEvidence),
            _ => Ok(None),
        }
    }

    pub fn begin_review(
        &mut self,
        plan_id: String,
        context: ContextRef,
    ) -> Result<Request, PlanReviewError> {
        self.expected = None;
        self.collecting = None;
        self.reviewed = None;
        self.next_offset = None;
        if !identifier(&plan_id) || !valid_context(&context) {
            return Err(PlanReviewError::InvalidSelection);
        }
        self.expected = Some((plan_id.clone(), context.clone()));
        Ok(Request::PlanReview { plan_id, context })
    }

    /// Return the next digest-bound proof page request, if one is needed.
    pub fn observe(&mut self, reply: &Reply) -> Result<Option<Request>, PlanReviewError> {
        let result = self.observe_inner(reply);
        if result.is_err()
            && (self.repair_evidence_enabled || matches!(reply, Reply::PlanRepairProofPage { .. }))
        {
            self.collecting = None;
            self.reviewed = None;
            self.expected = None;
            self.next_offset = None;
        }
        result
    }
    fn observe_inner(&mut self, reply: &Reply) -> Result<Option<Request>, PlanReviewError> {
        let Some((expected_id, expected_context)) = &self.expected else {
            return Ok(None);
        };
        match reply {
            Reply::PlanResult {
                plan_id: Some(id),
                status,
            } if id == expected_id => {
                self.collecting = None;
                self.reviewed = None;
                self.expected = None;
                return Err(PlanReviewError::Server(status.clone()));
            }
            Reply::PlanView {
                plan_id,
                context,
                plan_json,
                nodes,
                retirement_digest,
                evidence_digest,
            } if plan_id == expected_id => {
                if context != expected_context
                    || nodes.is_empty()
                    || nodes.len() > 32
                    || plan_json.len() > 16 * 1024
                    || evidence_digest
                        .as_deref()
                        .is_none_or(|digest| !digest_valid(digest))
                    || retirement_digest
                        .as_ref()
                        .is_some_and(|digest| !digest_valid(digest))
                {
                    return Err(PlanReviewError::UnexpectedEvidence);
                }
                let graph: Value = serde_json::from_str(plan_json)
                    .map_err(|_| PlanReviewError::UnexpectedEvidence)?;
                if graph["schema_version"].as_u64() != Some(1) {
                    return Err(PlanReviewError::UnexpectedEvidence);
                }
                let tasks = graph["tasks"]
                    .as_array()
                    .ok_or(PlanReviewError::UnexpectedEvidence)?;
                let ids: BTreeSet<_> = nodes.iter().map(|node| node.node_id.as_str()).collect();
                if ids.len() != nodes.len()
                    || tasks.len() != nodes.len()
                    || !tasks
                        .iter()
                        .all(|task| task["id"].as_str().is_some_and(|id| ids.contains(id)))
                {
                    return Err(PlanReviewError::UnexpectedEvidence);
                }
                let review = ReviewedPlan {
                    plan_id: plan_id.clone(),
                    context: context.clone(),
                    graph,
                    nodes: nodes.clone(),
                    prepared_goal_checks: Vec::new(),
                    repair_failures: self.repair_evidence_enabled.then(Vec::new),
                    repair_snapshot: None,
                    digest: retirement_digest.clone(),
                    evidence_digest: evidence_digest
                        .clone()
                        .ok_or(PlanReviewError::UnexpectedEvidence)?,
                };
                self.collecting = Some(review);
                self.next_offset = Some(0);
            }
            Reply::PlanProofPage {
                plan_id,
                context,
                digest,
                offset,
                nodes,
                next_offset,
                prepared_goal_checks,
            }
            | Reply::PlanRepairProofPage {
                plan_id,
                context,
                digest,
                offset,
                nodes,
                next_offset,
                prepared_goal_checks,
                ..
            } if plan_id == expected_id => {
                let review = self
                    .collecting
                    .as_mut()
                    .ok_or(PlanReviewError::UnexpectedEvidence)?;
                let start = *offset as usize;
                let end = start
                    .checked_add(nodes.len())
                    .ok_or(PlanReviewError::UnexpectedEvidence)?;
                if context != expected_context
                    || review.evidence_digest != *digest
                    || self.next_offset != Some(*offset)
                    || nodes.is_empty()
                    || nodes.len() > 8
                    || end > review.nodes.len()
                    || *next_offset != (end < review.nodes.len()).then_some(end as u32)
                {
                    return Err(PlanReviewError::UnexpectedEvidence);
                }
                match (self.repair_evidence_enabled, reply) {
                    (false, Reply::PlanProofPage { .. }) => {}
                    (
                        true,
                        Reply::PlanRepairProofPage {
                            repair_snapshot,
                            repair_failures,
                            ..
                        },
                    ) => {
                        if !digest_valid(repair_snapshot)
                            || review
                                .repair_snapshot
                                .as_ref()
                                .is_some_and(|old| old != repair_snapshot)
                            || (*offset != 0 && review.repair_snapshot.is_none())
                            || repair_failures.len() > nodes.len()
                        {
                            return Err(PlanReviewError::UnexpectedEvidence);
                        }
                        let accumulated = review
                            .repair_failures
                            .as_mut()
                            .ok_or(PlanReviewError::UnexpectedEvidence)?;
                        let mut ids: BTreeSet<_> =
                            accumulated.iter().map(|f| f.node_id.clone()).collect();
                        let mut operations: BTreeSet<_> =
                            accumulated.iter().map(|f| f.operation_id.clone()).collect();
                        for failure in repair_failures {
                            if !digest_valid(&failure.repair_digest)
                                || failure.validation_attempt == 0
                                || failure.exit_code == 0
                                || !identifier(&failure.operation_id)
                                || !ids.insert(failure.node_id.clone())
                                || !operations.insert(failure.operation_id.clone())
                                || !nodes.iter().any(|node| {
                                    node.node_id == failure.node_id
                                        && node.operation_id.as_deref()
                                            == Some(failure.operation_id.as_str())
                                        && matches!(
                                            node.state.as_str(),
                                            "failed" | "unknown" | "in_flight"
                                        )
                                        && node
                                            .proof
                                            .as_ref()
                                            .is_some_and(|proof| proof.task_id.is_some())
                                })
                            {
                                return Err(PlanReviewError::UnexpectedEvidence);
                            }
                        }
                        accumulated.extend_from_slice(repair_failures);
                        review.repair_snapshot = Some(repair_snapshot.clone());
                    }
                    _ => return Err(PlanReviewError::UnexpectedEvidence),
                }
                let checks = match (self.prepared_goal_evidence_enabled, prepared_goal_checks) {
                    (false, None) => &[][..],
                    (true, Some(checks)) if checks.len() <= nodes.len() => checks.as_slice(),
                    _ => return Err(PlanReviewError::UnexpectedEvidence),
                };
                let mut checked_nodes: BTreeSet<_> = review
                    .prepared_goal_checks
                    .iter()
                    .map(|c| c.node_id.as_str())
                    .collect();
                let mut checked_operations: BTreeSet<_> = review
                    .prepared_goal_checks
                    .iter()
                    .map(|c| c.operation_id.as_str())
                    .collect();
                for check in checks {
                    if check.node_id.is_empty()
                        || check.node_id.len() > 192
                        || check.node_id.chars().any(char::is_control)
                        || !identifier(&check.operation_id)
                        || !checked_nodes.insert(check.node_id.as_str())
                        || !checked_operations.insert(check.operation_id.as_str())
                        || !nodes.iter().any(|node| {
                            node.node_id == check.node_id
                                && node.operation_id.as_deref() == Some(check.operation_id.as_str())
                                && node.proof.is_some()
                                && (check.verdict
                                    == companion_protocol::PreparedGoalVerdict::Matched
                                    || node.state != "completed"
                                        && node
                                            .proof
                                            .as_ref()
                                            .and_then(|p| p.receipt.as_ref())
                                            .is_none_or(|r| !r.verified))
                        })
                    {
                        return Err(PlanReviewError::UnexpectedEvidence);
                    }
                }
                for (expected, observed) in review.nodes[start..end].iter_mut().zip(nodes) {
                    if expected.node_id != observed.node_id
                        || expected.operation_id != observed.operation_id
                        || expected.state != observed.state
                        || !proof_valid(observed, context, review.digest.is_some())
                    {
                        return Err(PlanReviewError::UnexpectedEvidence);
                    }
                    expected.proof = observed.proof.clone();
                }
                review.prepared_goal_checks.extend_from_slice(checks);
                self.next_offset = *next_offset;
                if next_offset.is_none() {
                    self.reviewed = self.collecting.take();
                    self.expected = None;
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        }
        let review = self
            .collecting
            .as_ref()
            .ok_or(PlanReviewError::UnexpectedEvidence)?;
        if self.repair_evidence_enabled {
            return Ok(Some(Request::PlanRepairProofRead {
                plan_id: review.plan_id.clone(),
                context: review.context.clone(),
                digest: review.evidence_digest.clone(),
                offset: self
                    .next_offset
                    .ok_or(PlanReviewError::UnexpectedEvidence)?,
                repair_snapshot: review.repair_snapshot.clone(),
            }));
        }
        Ok(Some(Request::PlanProofRead {
            plan_id: review.plan_id.clone(),
            context: review.context.clone(),
            digest: review.evidence_digest.clone(),
            offset: self
                .next_offset
                .ok_or(PlanReviewError::UnexpectedEvidence)?,
        }))
    }

    pub fn reviewed(&self) -> Option<&ReviewedPlan> {
        self.reviewed.as_ref()
    }
    pub fn confirm_retirement(
        &mut self,
        observed_digest: &str,
    ) -> Result<Request, PlanReviewError> {
        let review = self.reviewed.as_ref().ok_or(PlanReviewError::NoReview)?;
        let digest = review
            .digest
            .as_deref()
            .ok_or(PlanReviewError::NotRetirable)?;
        if digest != observed_digest {
            return Err(PlanReviewError::ConfirmationMismatch);
        }
        let request = Request::PlanRetire {
            plan_id: review.plan_id.clone(),
            context: review.context.clone(),
            digest: observed_digest.into(),
        };
        self.reviewed = None;
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use companion_protocol::{PlanOperationProof, PlanReceiptView};

    fn check(index: usize) -> PreparedGoalCheck {
        PreparedGoalCheck {
            node_id: format!("node-{index}"),
            operation_id: format!("op-{index}"),
            verdict: companion_protocol::PreparedGoalVerdict::Matched,
        }
    }
    fn checked_page(
        offset: u32,
        nodes: Vec<PlanNodeView>,
        next_offset: Option<u32>,
        checks: Option<Vec<PreparedGoalCheck>>,
    ) -> Reply {
        Reply::PlanProofPage {
            plan_id: "plan-fixture".into(),
            context: context(),
            digest: "e".repeat(64),
            offset,
            nodes,
            next_offset,
            prepared_goal_checks: checks,
        }
    }
    #[test]
    fn goal_checks_publish_only_after_complete_matching_negotiated_pages() {
        let mut controller = PlanController::default();
        controller.set_prepared_goal_evidence_enabled(true);
        begin(&mut controller);
        controller
            .observe(&base(vec![node(0), node(1)], None))
            .unwrap();
        controller
            .observe(&checked_page(
                0,
                vec![proved(node(0))],
                Some(1),
                Some(vec![check(0)]),
            ))
            .unwrap();
        assert!(controller.reviewed().is_none());
        assert!(matches!(
            controller.observe(&checked_page(1, vec![proved(node(1))], None, None)),
            Err(PlanReviewError::UnexpectedEvidence)
        ));
        assert!(controller.reviewed().is_none());
        controller
            .observe(&checked_page(1, vec![proved(node(1))], None, Some(vec![])))
            .unwrap();
        assert_eq!(
            controller.reviewed().unwrap().prepared_goal_checks(),
            [check(0)]
        );
        controller.set_prepared_goal_evidence_enabled(false);
        assert!(controller.reviewed().is_none());
    }
    #[test]
    fn duplicate_goal_checks_are_rejected_within_an_otherwise_valid_page() {
        let mut controller = PlanController::default();
        controller.set_prepared_goal_evidence_enabled(true);
        begin(&mut controller);
        controller
            .observe(&base(vec![node(0), node(1)], None))
            .unwrap();
        let reply = checked_page(
            0,
            vec![proved(node(0)), proved(node(1))],
            None,
            Some(vec![check(0), check(0)]),
        );
        assert!(matches!(
            controller.observe(&reply),
            Err(PlanReviewError::UnexpectedEvidence)
        ));
        assert!(controller.reviewed().is_none());
    }

    #[test]
    fn goal_check_validation_rejects_scope_digest_binding_presence_and_duplicates() {
        for invalid in 0..9 {
            let mut controller = PlanController::default();
            controller.set_prepared_goal_evidence_enabled(invalid != 8);
            begin(&mut controller);
            controller.observe(&base(vec![node(0)], None)).unwrap();
            let mut page = checked_page(0, vec![proved(node(0))], None, Some(vec![check(0)]));
            if let Reply::PlanProofPage {
                context,
                digest,
                nodes,
                prepared_goal_checks,
                ..
            } = &mut page
            {
                match invalid {
                    0 => *prepared_goal_checks = None,
                    1 => context.revision += 1,
                    2 => *digest = "f".repeat(64),
                    3 => prepared_goal_checks.as_mut().unwrap()[0].node_id = "foreign".into(),
                    4 => prepared_goal_checks.as_mut().unwrap()[0].operation_id = "wrong".into(),
                    5 => prepared_goal_checks.as_mut().unwrap().push(check(0)),
                    6 => nodes[0].proof = None,
                    7 => {
                        prepared_goal_checks.as_mut().unwrap()[0].verdict =
                            companion_protocol::PreparedGoalVerdict::Mismatch
                    }
                    _ => {}
                }
            }
            assert!(
                matches!(
                    controller.observe(&page),
                    Err(PlanReviewError::UnexpectedEvidence)
                ),
                "case {invalid}"
            );
            assert!(controller.reviewed().is_none());
        }
    }

    fn context() -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        }
    }
    fn base(nodes: Vec<PlanNodeView>, digest: Option<String>) -> Reply {
        let tasks: Vec<_> = nodes.iter().map(|node| serde_json::json!({"id":node.node_id, "role":"coding", "description":"Review this plan", "dependencies":[]})).collect();
        Reply::PlanView {
            plan_id: "plan-fixture".into(),
            context: context(),
            plan_json: serde_json::json!({"schema_version":1,"tasks":tasks}).to_string(),
            nodes,
            evidence_digest: Some(digest.clone().unwrap_or_else(|| "e".repeat(64))),
            retirement_digest: digest,
        }
    }
    fn node(index: usize) -> PlanNodeView {
        PlanNodeView {
            node_id: format!("node-{index}"),
            operation_id: Some(format!("op-{index}")),
            state: "completed".into(),
            proof: None,
        }
    }
    fn proved(mut node: PlanNodeView) -> PlanNodeView {
        node.proof = Some(PlanOperationProof {
            origin: context(),
            task_id: Some("task-fixture".into()),
            owner_state: "succeeded".into(),
            report_revision: 3,
            receipt: Some(PlanReceiptView {
                executor: "host".into(),
                reference: "task-fixture".into(),
                verified: true,
            }),
        });
        node
    }
    fn begin(controller: &mut PlanController) {
        controller
            .begin_review("plan-fixture".into(), context())
            .unwrap();
    }
    fn failed_node(index: usize) -> PlanNodeView {
        let mut node = proved(node(index));
        node.state = "failed".into();
        let proof = node.proof.as_mut().unwrap();
        proof.owner_state = "failed".into();
        proof.receipt.as_mut().unwrap().verified = false;
        node
    }
    fn repair_page(offset: u32, end: usize, snapshot: &str) -> Reply {
        Reply::PlanRepairProofPage {
            context: context(),
            plan_id: "plan-fixture".into(),
            digest: "e".repeat(64),
            offset,
            nodes: (offset as usize..end).map(failed_node).collect(),
            next_offset: (end < 9).then_some(end as u32),
            repair_snapshot: snapshot.into(),
            prepared_goal_checks: None,
            repair_failures: (offset as usize..end)
                .map(|i| PlanRepairFailure {
                    node_id: format!("node-{i}"),
                    operation_id: format!("op-{i}"),
                    repair_digest: "b".repeat(64),
                    validation_attempt: 1,
                    exit_code: 7,
                })
                .collect(),
        }
    }
    #[test]
    fn repair_evidence_pages_are_snapshot_bound_and_published_only_complete() {
        let mut c = PlanController::default();
        c.set_repair_evidence_enabled(true);
        begin(&mut c);
        let first = c
            .observe(&base((0..9).map(failed_node).collect(), None))
            .unwrap()
            .unwrap();
        assert!(matches!(
            first,
            Request::PlanRepairProofRead {
                offset: 0,
                repair_snapshot: None,
                ..
            }
        ));
        let next = c
            .observe(&repair_page(0, 8, &"a".repeat(64)))
            .unwrap()
            .unwrap();
        assert!(
            matches!(next, Request::PlanRepairProofRead { offset: 8, repair_snapshot: Some(ref snapshot), .. } if snapshot == &"a".repeat(64))
        );
        assert!(c.reviewed().is_none());
        c.observe(&repair_page(8, 9, &"a".repeat(64))).unwrap();
        assert_eq!(c.reviewed().unwrap().repair_failures().unwrap().len(), 9);
    }
    #[test]
    fn repair_evidence_rejects_replacement_malformed_rows_and_legacy_mixing() {
        for invalid in 0..8 {
            let mut c = PlanController::default();
            c.set_repair_evidence_enabled(true);
            begin(&mut c);
            c.observe(&base((0..9).map(failed_node).collect(), None))
                .unwrap();
            c.observe(&repair_page(0, 8, &"a".repeat(64))).unwrap();
            let mut page = repair_page(8, 9, &"a".repeat(64));
            if let Reply::PlanRepairProofPage {
                repair_snapshot,
                repair_failures,
                ..
            } = &mut page
            {
                match invalid {
                    0 => *repair_snapshot = "c".repeat(64),
                    1 => repair_failures[0].validation_attempt = 0,
                    2 => repair_failures[0].exit_code = 0,
                    3 => repair_failures[0].repair_digest = "A".repeat(64),
                    4 => repair_failures[0].node_id = "node-0".into(),
                    5 => repair_failures[0].operation_id = "op-0".into(),
                    6 => repair_failures.push(repair_failures[0].clone()),
                    _ => {}
                }
            }
            if invalid == 7 {
                page = checked_page(8, vec![failed_node(8)], None, None);
            }
            assert!(matches!(
                c.observe(&page),
                Err(PlanReviewError::UnexpectedEvidence)
            ));
            assert!(c.reviewed().is_none());
            assert!(
                c.observe(&repair_page(8, 9, &"a".repeat(64)))
                    .unwrap()
                    .is_none(),
                "rejected collection cannot resume"
            );
        }
    }

    #[test]
    fn complete_proof_pages_preserve_exact_selected_context_and_digest() {
        let mut controller = PlanController::default();
        begin(&mut controller);
        let nodes: Vec<_> = (0..10).map(node).collect();
        let digest = "a".repeat(64);
        let first = controller
            .observe(&base(nodes.clone(), Some(digest.clone())))
            .unwrap()
            .unwrap();
        assert!(
            matches!(first, Request::PlanProofRead { offset: 0, digest: d, .. } if d == digest)
        );
        assert_eq!(
            controller.confirm_retirement(&digest),
            Err(PlanReviewError::NoReview)
        );
        let page = |offset, end, next_offset| Reply::PlanProofPage {
            plan_id: "plan-fixture".into(),
            context: context(),
            digest: digest.clone(),
            offset,
            nodes: nodes[offset as usize..end]
                .iter()
                .cloned()
                .map(proved)
                .collect(),
            next_offset,
            prepared_goal_checks: None,
        };
        let next = controller.observe(&page(0, 8, Some(8))).unwrap().unwrap();
        assert!(matches!(next, Request::PlanProofRead { offset: 8, .. }));
        assert!(controller.observe(&page(8, 10, None)).unwrap().is_none());
        assert_eq!(controller.reviewed().unwrap().context(), &context());
        assert_eq!(
            controller.confirm_retirement(&"b".repeat(64)),
            Err(PlanReviewError::ConfirmationMismatch)
        );
        let request = controller.confirm_retirement(&digest).unwrap();
        assert!(
            matches!(request, Request::PlanRetire { context: c, plan_id, digest: d }
            if c == context() && plan_id == "plan-fixture" && d == digest)
        );
        assert_eq!(
            controller.confirm_retirement(&digest),
            Err(PlanReviewError::NoReview)
        );
    }
    #[test]
    fn changed_scope_digest_page_or_receipt_refuses_confirmation() {
        for mismatch in 0..4 {
            let mut controller = PlanController::default();
            begin(&mut controller);
            let digest = "a".repeat(64);
            controller
                .observe(&base(vec![node(0)], Some(digest.clone())))
                .unwrap();
            let mut origin = context();
            let mut nodes = vec![proved(node(0))];
            let mut received_digest = digest.clone();
            match mismatch {
                0 => origin.revision += 1,
                1 => received_digest = "b".repeat(64),
                2 => {
                    nodes[0]
                        .proof
                        .as_mut()
                        .unwrap()
                        .receipt
                        .as_mut()
                        .unwrap()
                        .reference = "another-task".into()
                }
                _ => nodes[0].proof = None,
            }
            let reply = Reply::PlanProofPage {
                prepared_goal_checks: None,
                plan_id: "plan-fixture".into(),
                context: origin,
                digest: received_digest,
                offset: 0,
                nodes,
                next_offset: None,
            };
            assert_eq!(
                controller.observe(&reply),
                Err(PlanReviewError::UnexpectedEvidence)
            );
            assert_eq!(
                controller.confirm_retirement(&digest),
                Err(PlanReviewError::NoReview)
            );
        }
    }
    #[test]
    fn catalog_requires_exact_context_and_qualified_counted_metadata() {
        let scope = context();
        assert!(
            matches!(PlanController::catalog_request(scope.clone()).unwrap(), Request::PlanCatalog { context } if context == scope)
        );
        let entry = companion_protocol::PlanCatalogEntry {
            plan_id: "plan-fixture".into(),
            label: "Reviewed method".into(),
            origin: scope.clone(),
            control: None,
            node_count: 2,
            state: "unstarted".into(),
            counts: Some(companion_protocol::PlanNodeCounts {
                ready: 1,
                blocked: 1,
                ..Default::default()
            }),
            retirable: true,
            detail: None,
        };
        let reply = Reply::PlanCatalog {
            context: scope.clone(),
            plans: vec![entry],
        };
        assert_eq!(
            PlanController::catalog_entries(&reply, &scope)
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        let mut revised = scope.clone();
        revised.revision += 1;
        assert_eq!(
            PlanController::catalog_entries(&reply, &revised),
            Err(PlanReviewError::UnexpectedEvidence)
        );
        let mut invalid = reply.clone();
        if let Reply::PlanCatalog { plans, .. } = &mut invalid {
            plans[0].origin.pane_id = "foreign".into();
        }
        assert_eq!(
            PlanController::catalog_entries(&invalid, &scope),
            Err(PlanReviewError::UnexpectedEvidence)
        );
        if let Reply::PlanCatalog { plans, .. } = &mut invalid {
            plans[0].origin = scope.clone();
            plans[0].node_count = 3;
        }
        assert_eq!(
            PlanController::catalog_entries(&invalid, &scope),
            Err(PlanReviewError::UnexpectedEvidence)
        );
    }

    #[test]
    fn legacy_plan_view_round_trips_but_cannot_grant_new_review_authority() {
        let mut unsent = node(0);
        unsent.operation_id = None;
        unsent.state = "ready".into();
        let mut old_json = serde_json::to_value(base(vec![unsent], Some("a".repeat(64)))).unwrap();
        old_json.as_object_mut().unwrap().remove("evidence_digest");
        let decoded: Reply = serde_json::from_value(old_json.clone()).unwrap();
        assert!(matches!(
            &decoded,
            Reply::PlanView {
                evidence_digest: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&decoded).unwrap(), old_json);
        let mut controller = PlanController::default();
        begin(&mut controller);
        assert_eq!(
            controller.observe(&decoded),
            Err(PlanReviewError::UnexpectedEvidence)
        );
        assert_eq!(
            controller.confirm_retirement(&"a".repeat(64)),
            Err(PlanReviewError::NoReview)
        );
    }

    #[test]
    fn unknown_owner_plan_can_be_inspected_but_never_confirmed() {
        let mut controller = PlanController::default();
        begin(&mut controller);
        let mut unknown = node(0);
        unknown.state = "unknown".into();
        assert!(controller
            .observe(&base(vec![unknown.clone()], None))
            .unwrap()
            .is_some());
        controller
            .observe(&Reply::PlanProofPage {
                prepared_goal_checks: None,
                plan_id: "plan-fixture".into(),
                context: context(),
                digest: "e".repeat(64),
                offset: 0,
                nodes: vec![unknown],
                next_offset: None,
            })
            .unwrap();
        assert!(controller.reviewed().is_some());
        assert_eq!(
            controller.confirm_retirement(&"a".repeat(64)),
            Err(PlanReviewError::NotRetirable)
        );
    }
    #[test]
    fn terminal_safe_json_round_trips_bidi_and_non_bmp_context_without_changing_digest() {
        let mut controller = PlanController::default();
        begin(&mut controller);
        let special = "node-\u{202e}-\u{e0001}-中";
        let mut unsent = node(0);
        unsent.node_id = special.into();
        unsent.operation_id = None;
        unsent.state = "ready".into();
        let digest = "a".repeat(64);
        controller
            .observe(&base(vec![unsent.clone()], Some(digest.clone())))
            .unwrap();
        controller
            .observe(&Reply::PlanProofPage {
                prepared_goal_checks: None,
                plan_id: "plan-fixture".into(),
                context: context(),
                digest: digest.clone(),
                offset: 0,
                nodes: vec![unsent],
                next_offset: None,
            })
            .unwrap();
        let rendered = controller.reviewed().unwrap().render();
        assert!(!rendered.contains('\u{202e}'));
        assert!(!rendered.contains('\u{e0001}'));
        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["nodes"][0]["node_id"], special);
        assert_eq!(parsed["plan"]["tasks"][0]["id"], special);
        assert_eq!(parsed["retirement_digest"], digest);
    }
}
