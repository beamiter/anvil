//! Project-bound plan authoring, evidence review and explicit retirement.
use crate::{
    plan_review::{PlanController, PlanReviewError},
    plan_selection::PlanSelectionController,
    CognitionProposal, ContextRef, PlanCatalogEntry, PlanNodeView, ProposalChange, Reply, Request,
    SharedHost,
};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

const MAX_TASKS: usize = 32;
const MAX_GRAPH_BYTES: usize = 16 * 1024;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Catalog,
    Create {
        tasks: Vec<DraftTask>,
    },
    Review {
        plan_id: String,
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
    pub status: String,
    pub saved_plan: Option<String>,
    pub review: Option<Review>,
    pub proposals: Vec<Proposal>,
    pub binding: Option<Binding>,
    pub receiver_address: String,
    pub transfer: Option<TransferCode>,
}

#[derive(Clone, Serialize)]
pub struct TransferCode {
    pub plan_id: String,
    pub code: String,
    #[serde(skip)]
    expires: Instant,
}

#[derive(Clone, Serialize)]
pub struct Proposal {
    pub proposal_id: String,
    pub digest: String,
    pub title: String,
    pub text: String,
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
}

#[derive(Clone, Serialize)]
pub struct Review {
    pub plan_id: String,
    pub graph: serde_json::Value,
    pub nodes: Vec<PlanNodeView>,
    pub retirement_digest: Option<String>,
}

enum Operation {
    Catalog,
    Create,
    Review(String),
    Bind(BindIntent),
    Approve(Binding),
    Export {
        plan_id: String,
        receiver: ContextRef,
    },
    Claim(String),
    Retire(String),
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
    selection: PlanSelectionController,
    status: String,
    saved_plan: Option<String>,
    binding: Option<Binding>,
    transfer: Option<TransferCode>,
}

impl PlanWorkCard {
    pub fn enabled(host: &SharedHost) -> bool {
        host.gate.admits_work_card()
            && host.gate.proposals_supported()
            && host.gate.delegation_supported()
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
                retirement_digest: review.retirement_digest().map(str::to_owned),
            });
        Some(View {
            project_id,
            rows: self.catalog.clone(),
            loaded: self.loaded,
            pending: self.pending.is_some(),
            status: self.status.clone(),
            saved_plan: self.saved_plan.clone(),
            review,
            proposals: host
                .proposals
                .proposals()
                .filter(|proposal| &proposal.context == context)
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
            binding: self.binding.clone(),
            receiver_address: serde_json::to_string(context).expect("context address"),
            transfer: self.transfer.clone(),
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
        if !Self::enabled(host) || context.project_id.is_none() {
            return Err("Choose a Workspace project connected to Eva.".into());
        }
        if self.pending.is_some() {
            return Err("Wait for the current plan request to finish.".into());
        }
        let (request, operation, message) = match action {
            Action::Catalog => {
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
                let proposal = exact_proposal(
                    host,
                    &context,
                    &binding.proposal_id,
                    &binding.proposal_digest,
                )
                .ok_or("The bound suggestion is no longer available.")?;
                let request = self
                    .selection
                    .approve_selected(&context, proposal)
                    .map_err(|error| error.to_string())?;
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
                (
                    self.controller
                        .confirm_retirement(&digest)
                        .map_err(|error| error.to_string())?,
                    Operation::Retire(plan_id),
                    "Retiring the reviewed plan…",
                )
            }
        };
        self.queue(host, context, request, operation);
        self.status = message.into();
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
        if self
            .transfer
            .take_if(|offer| offer.expires <= now)
            .is_some()
            && self.status == "Plan transfer code created."
        {
            self.status = "The plan transfer code expired.".into();
        }
        if let Some(expired) = self.pending.take_if(|pending| pending.deadline <= now) {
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
                | Operation::Approve(_)
                | Operation::Claim(_) => {
                    self.loaded = false;
                    self.catalog.clear();
                    "Plan change unconfirmed. Reload the project plans before trying again."
                }
                _ => "Eva did not confirm the plan request. Reload or review the plan again.",
            }
            .into();
        }
        while let Some(reply) = host.take_plan() {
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
                exact_proposal(
                    host,
                    context,
                    &binding.proposal_id,
                    &binding.proposal_digest,
                )
                .is_some()
            })
        }) {
            self.binding = None;
            self.selection.reset();
        }
    }

    fn observe(&mut self, host: &mut SharedHost, pending: Pending, reply: Reply) {
        match (&pending.operation, reply) {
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

    fn control_transferred(&mut self, host: &mut SharedHost, plan_id: &str) {
        self.catalog.retain(|row| row.plan_id != plan_id);
        self.transfer.take_if(|offer| offer.plan_id == plan_id);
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
            | Operation::Retire(id)
            | Operation::Export { plan_id: id, .. } => id == plan_id,
            Operation::Bind(intent) => intent.plan_id == plan_id,
            Operation::Approve(binding) => binding.plan_id == plan_id,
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
        self.status = status.into();
        match PlanController::catalog_request(context.clone()) {
            Ok(request) => self.queue(host, context, request, Operation::Catalog),
            Err(error) => self.status = error.to_string(),
        }
    }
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

fn outcome(status: &str) -> &'static str {
    match status {
        "stale_context" | "plan_scope_mismatch" => {
            "The project context changed. Load its plans again."
        }
        "invalid_plan" => "Check the task IDs, descriptions and dependencies.",
        "plan_store_full" => "This workspace has reached its saved plan limit.",
        "plan_retirement_stale" => "The plan changed. Review it again before retiring it.",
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
