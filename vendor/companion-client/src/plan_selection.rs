//! Two explicit steps for delegating a reviewed task to a ready plan node.
use crate::plans::ReviewedPlan;
use companion_protocol::{
    identifier, valid_proposal, CognitionProposal, ContextRef, ProposalChange, Reply, Request,
};

#[derive(Debug, PartialEq, Eq)]
pub enum SelectionError {
    NodeUnavailable,
    ProposalUnavailable,
    StaleReceipt,
    SelectionUnavailable,
    Server(String),
}

impl std::fmt::Display for SelectionError {
    fn fmt(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NodeUnavailable => output.write_str("Review a ready node in the current plan."),
            Self::ProposalUnavailable => output.write_str("Review a current task suggestion."),
            Self::StaleReceipt => {
                output.write_str("The received selection no longer matches the review.")
            }
            Self::SelectionUnavailable => {
                output.write_str("Confirm the exact bound suggestion before approving it.")
            }
            Self::Server(status) => write!(
                output,
                "Eva could not bind the reviewed suggestion ({status})."
            ),
        }
    }
}

impl std::error::Error for SelectionError {}

struct Review {
    request_id: String,
    context: ContextRef,
    plan_id: String,
    node_id: String,
    proposal_id: String,
    proposal_digest: String,
    evidence_digest: String,
}

struct Selected {
    review: Review,
    selection_id: String,
}

#[derive(Default)]
pub struct PlanSelectionController {
    pending: Option<Review>,
    selected: Option<Selected>,
}

impl PlanSelectionController {
    pub fn begin_selection(
        &mut self,
        request_id: String,
        reviewed: &ReviewedPlan,
        node_id: &str,
        proposal: &CognitionProposal,
    ) -> Result<Request, SelectionError> {
        if !identifier(&request_id)
            || !reviewed
                .nodes()
                .iter()
                .any(|node| node.node_id == node_id && node.state == "ready")
        {
            return Err(SelectionError::NodeUnavailable);
        }
        if &proposal.context != reviewed.context()
            || !matches!(proposal.change, ProposalChange::AgentTask { .. })
            || !valid_proposal(proposal)
        {
            return Err(SelectionError::ProposalUnavailable);
        }
        let review = Review {
            request_id,
            context: reviewed.context().clone(),
            plan_id: reviewed.plan_id().into(),
            node_id: node_id.into(),
            proposal_id: proposal.proposal_id.clone(),
            proposal_digest: proposal.digest.clone(),
            evidence_digest: reviewed.evidence_digest().into(),
        };
        let request = Request::PlanSelectReviewed {
            request_id: review.request_id.clone(),
            context: review.context.clone(),
            plan_id: review.plan_id.clone(),
            node_id: review.node_id.clone(),
            proposal_id: review.proposal_id.clone(),
            proposal_digest: review.proposal_digest.clone(),
            evidence_digest: review.evidence_digest.clone(),
        };
        self.selected = None;
        self.pending = Some(review);
        Ok(request)
    }

    pub fn observe(&mut self, reply: &Reply) -> Result<bool, SelectionError> {
        let Reply::PlanSelectionResult {
            request_id,
            context,
            plan_id,
            node_id,
            proposal_id,
            proposal_digest,
            evidence_digest,
            selection_id,
            status,
        } = reply
        else {
            return Ok(false);
        };
        let Some(review) = self
            .pending
            .take_if(|review| &review.request_id == request_id)
        else {
            return Ok(false);
        };
        if context != &review.context
            || plan_id != &review.plan_id
            || node_id != &review.node_id
            || proposal_id != &review.proposal_id
            || proposal_digest != &review.proposal_digest
            || evidence_digest != &review.evidence_digest
        {
            return Err(SelectionError::StaleReceipt);
        }
        if status != "plan_node_selected" {
            return Err(SelectionError::Server(status.clone()));
        }
        let selection_id = selection_id
            .as_ref()
            .filter(|id| identifier(id))
            .ok_or(SelectionError::StaleReceipt)?;
        self.selected = Some(Selected {
            review,
            selection_id: selection_id.clone(),
        });
        Ok(true)
    }

    pub fn selection_id(&self) -> Option<&str> {
        self.selected
            .as_ref()
            .map(|selected| selected.selection_id.as_str())
    }

    pub fn approve_selected(
        &mut self,
        current: &ContextRef,
        proposal: &CognitionProposal,
    ) -> Result<Request, SelectionError> {
        let selected = self
            .selected
            .take_if(|selected| {
                current == &selected.review.context
                    && &proposal.context == current
                    && proposal.proposal_id == selected.review.proposal_id
                    && proposal.digest == selected.review.proposal_digest
                    && matches!(proposal.change, ProposalChange::AgentTask { .. })
                    && valid_proposal(proposal)
            })
            .ok_or(SelectionError::SelectionUnavailable)?;
        Ok(Request::PlanApproveSelected {
            context: current.clone(),
            selection_id: selected.selection_id,
        })
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plans::PlanController;
    use companion_protocol::PlanNodeView;

    #[test]
    fn approval_consumes_only_the_exact_acknowledged_selection() {
        let context = ContextRef {
            host_id: "h".into(),
            pane_id: "p".into(),
            task_id: None,
            project_id: Some("project".into()),
            revision: 7,
        };
        let proposal = CognitionProposal {
            proposal_id: "proposal-1".into(),
            digest: "b".repeat(64),
            context: context.clone(),
            change: ProposalChange::AgentTask {
                title: "Build".into(),
                goal: "Compile the project.".into(),
            },
            explanation: "The ready build node can be assigned.".into(),
        };
        let nodes = vec![PlanNodeView {
            node_id: "build".into(),
            state: "ready".into(),
            operation_id: None,
            proof: None,
        }];
        let mut plans = PlanController::default();
        plans
            .begin_review("plan-1".into(), context.clone())
            .unwrap();
        plans.observe(&Reply::PlanView {
            plan_id:"plan-1".into(), context:context.clone(),
            plan_json: r#"{"schema_version":1,"tasks":[{"id":"build","role":"coding","description":"Build","dependencies":[]}]}"#.into(),
            nodes: nodes.clone(), evidence_digest: Some("c".repeat(64)), retirement_digest: None,
        }).unwrap();
        plans
            .observe(&Reply::PlanProofPage {
                prepared_goal_checks: None,
                plan_id: "plan-1".into(),
                context: context.clone(),
                digest: "c".repeat(64),
                offset: 0,
                nodes,
                next_offset: None,
            })
            .unwrap();
        let mut selection = PlanSelectionController::default();
        let Request::PlanSelectReviewed {
            proposal_digest,
            evidence_digest,
            ..
        } = selection
            .begin_selection(
                "request-1".into(),
                plans.reviewed().unwrap(),
                "build",
                &proposal,
            )
            .unwrap()
        else {
            panic!("binding request");
        };
        assert_eq!(proposal_digest, proposal.digest);
        assert_eq!(evidence_digest, "c".repeat(64));
        assert_eq!(
            selection.approve_selected(&context, &proposal),
            Err(SelectionError::SelectionUnavailable)
        );
        let reply = |request_id: &str| Reply::PlanSelectionResult {
            request_id: request_id.into(),
            context: context.clone(),
            plan_id: "plan-1".into(),
            node_id: "build".into(),
            proposal_id: proposal.proposal_id.clone(),
            proposal_digest: proposal_digest.clone(),
            evidence_digest: evidence_digest.clone(),
            selection_id: Some("selection-1".into()),
            status: "plan_node_selected".into(),
        };
        assert!(!selection.observe(&reply("old-request")).unwrap());
        assert!(selection.observe(&reply("request-1")).unwrap());
        assert_eq!(
            selection.approve_selected(
                &ContextRef {
                    revision: 8,
                    ..context.clone()
                },
                &proposal
            ),
            Err(SelectionError::SelectionUnavailable)
        );
        assert_eq!(
            selection.approve_selected(&context, &proposal).unwrap(),
            Request::PlanApproveSelected {
                context: context.clone(),
                selection_id: "selection-1".into()
            }
        );
        assert!(!selection.observe(&reply("request-1")).unwrap());
        assert_eq!(
            selection.approve_selected(&context, &proposal),
            Err(SelectionError::SelectionUnavailable)
        );
    }
}
