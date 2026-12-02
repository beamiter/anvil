//! Bounded plan replies tagged with the work-card generation that requested
//! them. Old pending tags survive context changes so a late legacy PlanResult
//! cannot be mistaken for a new project's creation or retirement result.
use companion_protocol::{ContextRef, Reply, Request};
use std::collections::VecDeque;

const LIMIT: usize = 32;
struct Pending {
    context: ContextRef,
    generation: u64,
    kind: Expected,
}
enum Expected {
    Catalog,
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
            Request::PlanCatalog { context } => (context, Expected::Catalog),
            Request::PlanRead { context, plan_id } | Request::PlanReview { context, plan_id } => {
                (context, Expected::View(plan_id.clone()))
            }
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
            Request::PlanRetire {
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
                | Reply::PlanView { .. }
                | Reply::PlanProofPage { .. }
                | Reply::PlanResult { .. }
                | Reply::PlanSelectionResult { .. }
                | Reply::PlanApprovalResult { .. }
                | Reply::PlanTransferOffer { .. }
                | Reply::PlanTransferResult { .. }
                | Reply::PlanControlTransferred { .. }
        )
    }
    pub fn observe(&mut self, reply: Reply, enabled: bool) -> Result<bool, ()> {
        if let Reply::PlanControlTransferred { context, .. } = &reply {
            if enabled && self.context.as_ref() == Some(context) {
                if self.replies.len() >= LIMIT {
                    return Err(());
                }
                self.replies.push_back(reply);
                return Ok(true);
            }
            return Ok(false);
        }
        let Some(pending) = self.pending.pop_front() else {
            return Ok(false);
        };
        let matching = match (&pending.kind, &reply) {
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
                Expected::View(id) | Expected::Result(id) | Expected::Proof { id, .. },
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
}
