//! Bounded, content-free coordination protocol. Same-UID peers are not a security boundary.
pub mod workspace;
use serde::{Deserialize, Serialize};
pub use workspace::*;
pub mod history;
pub mod proactivity;
pub mod provider;
pub mod strict_json;
pub mod x11_loss;
pub use proactivity::{ProactivityAction, ProactivityStatus, ProactivityView};
pub const VERSION: u16 = 1;
pub const MAX_FRAME: usize = 65536;
pub const MAX_REGIONS: usize = 64;
pub const MAX_RETAINED_PLAN_REPORTS: usize = 128;
pub const RETAINED_PLAN_REPORTS_PAGE_SIZE: usize = 8;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Token {
    pub companion_id: String,
    pub host_id: String,
    pub incarnation: u64,
    pub boot_id: String,
    pub epoch: u64,
    pub surface_id: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RetirementCapability {
    None,
    NativePresented,
    CompositorPresented,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub id: String,
    pub incarnation: u64,
    pub surface_id: String,
    pub retirement: RetirementCapability,
}
/// Features are negotiated only through the opt-in extended host handshake.
/// Legacy Hello/Accepted frames retain their exact schema and semantics.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostFeature {
    WithdrawalResumeV1,
    /// Explicit read-only dialogue history pages. Requires `WithdrawalResumeV1`.
    DialogueHistoryV1,
    /// Explicit review of Eva's retained spoken reply for memory. Requires history.
    VoiceTextV1,
    /// Proactive notices from validated background cognition. Requires voice text.
    CognitionNoticeV1,
    /// Reviewable proposals (watch a task, remember something) and goals. Requires notices.
    CognitionProposalV1,
    /// Agent-task handoffs into the host's own task composer, and their receipts.
    /// Requires proposals.
    CognitionDelegationV1,
    /// Scoped recent dialogue and explicit controls for reusable selection consent.
    ConversationContextV1,
    /// Provider turn stage updates in addition to the original dialogue response.
    DialogueProgressV1,
    /// Explicit one-use moves of a conversation's clean working context.
    ConversationTransferV1,
    /// Per-turn model choice and local provider settings.
    ProviderControlsV1,
    /// Temporary, scoped suppression of model-initiated suggestions.
    ProactivityControlsV1,
    /// Exact earlier exchanges included in the current conversation request.
    /// Requires conversation context and follows the history withdrawal rules.
    ConversationSourcesV1,
    /// A GTK host may identify its single native X11 drawing surface.
    X11LossV1,
    /// Stored provenance and revision timestamps in the memory management list.
    MemoryManagementMetadataV1,
    /// Read-only desktop diagnostics while the previous body awaits clearance.
    OwnerDiagnosticsV1,
    /// Register the actual native Wayland toplevel for later location lookup.
    WaylandOwnerLocationV1,
    /// Explicit reviewed confidence changes and optional management metadata.
    MemoryConfidenceV1,
    /// One-use reviewed project material packets with typed source revisions.
    WorkspaceContextV1,
    /// Native authors can request and display an exact typed memory review.
    /// Requires memory management metadata so edits can retain the saved kind.
    MemoryTypedV1,
    /// Explicit plan repair proposals from authenticated failed verification. Requires delegation.
    PlanRepairV1,
    /// Bounded excerpts from older exchanges with explicit source IDs.
    /// Requires conversation sources and context.
    ConversationCompactionV1,
    /// Metadata heartbeats for an explicitly linked native task.
    /// Requires delegation and proactivity controls.
    AgentTaskProgressV1,
    /// Local observations addressed to the current project. Requires proactivity controls.
    ProjectNoticesV1,
    /// Authenticated terminal process observations. Requires proactivity controls.
    TerminalHostNoticesV1,
    /// Validation observations bound to the exact current plan controller context.
    /// Requires delegation and proactivity controls.
    PlanValidationNoticesV1,
    /// Explicit scoped reads of retained plan reports. Requires delegation.
    RetainedPlanReportsV1,
    /// Explicitly reviewed report sealing and retention. Requires retained report reads.
    PlanReportRetentionV1,
    /// Explicit reviewed release and revocation notices. Requires retained report reads.
    PlanReportReleaseV1,
    /// Durable explicitly issued active-plan recovery tickets. Requires delegation.
    PlanRecoveryV1,
    /// Durable recovery tickets for exact retained report grants. Requires retained reads.
    PlanReportRecoveryV1,
    /// Exact consumed-transfer working history in Context pages. Requires transfer.
    TransferredDialogueHistoryV1,
    /// Explicit ready-node preparation; requires proposals and delegation.
    PlanNodePreparationV1,
    /// Saved-goal verdicts included in scoped plan proof pages. Requires delegation.
    PlanPreparedGoalEvidenceV1,
    /// Review a snapshot of authenticated failures and prepare from one exact receipt.
    PlanRepairEvidenceV1,
    /// Prepare a project procedure review from an authorized retained plan report.
    PlanReportProcedureV1,
    /// Owner-only task metadata for the current resident pose.
    WorkPoseV1,
    /// Neutral Calm idle is sampled on the active surface's local clock.
    LocalCalmIdleV1,
}
/// The only accepted feature sets; order is fixed so a list cannot smuggle duplicates.
pub fn valid_host_features(features: &[HostFeature]) -> bool {
    use HostFeature::*;
    let required = [
        WithdrawalResumeV1,
        DialogueHistoryV1,
        VoiceTextV1,
        CognitionNoticeV1,
        CognitionProposalV1,
    ];
    if features.len() <= required.len() {
        return !features.is_empty() && required.starts_with(features);
    }
    if !features.starts_with(&required) {
        return false;
    }
    if (features.contains(&PlanRepairV1)
        || features.contains(&PlanRecoveryV1)
        || features.contains(&PlanNodePreparationV1)
        || features.contains(&PlanPreparedGoalEvidenceV1))
        && !features.contains(&CognitionDelegationV1)
    {
        return false;
    }
    if features.contains(&RetainedPlanReportsV1) && !features.contains(&CognitionDelegationV1) {
        return false;
    }
    if (features.contains(&ConversationTransferV1) || features.contains(&ConversationSourcesV1))
        && !features.contains(&ConversationContextV1)
    {
        return false;
    }
    if features.contains(&TransferredDialogueHistoryV1)
        && !features.contains(&ConversationTransferV1)
    {
        return false;
    }
    if features.contains(&PlanRepairEvidenceV1) && !features.contains(&PlanRepairV1) {
        return false;
    }
    if features.contains(&ConversationCompactionV1) && !features.contains(&ConversationSourcesV1) {
        return false;
    }
    if features.contains(&AgentTaskProgressV1)
        && (!features.contains(&CognitionDelegationV1)
            || !features.contains(&ProactivityControlsV1))
    {
        return false;
    }
    if (features.contains(&ProjectNoticesV1) || features.contains(&TerminalHostNoticesV1))
        && !features.contains(&ProactivityControlsV1)
    {
        return false;
    }
    if features.contains(&PlanValidationNoticesV1)
        && !(features.contains(&CognitionDelegationV1) && features.contains(&ProactivityControlsV1))
    {
        return false;
    }
    if (features.contains(&PlanReportRetentionV1)
        || features.contains(&PlanReportReleaseV1)
        || features.contains(&PlanReportRecoveryV1)
        || features.contains(&PlanReportProcedureV1))
        && !features.contains(&RetainedPlanReportsV1)
    {
        return false;
    }
    if features.contains(&WaylandOwnerLocationV1) && !features.contains(&OwnerDiagnosticsV1) {
        return false;
    }
    if (features.contains(&MemoryConfidenceV1) || features.contains(&MemoryTypedV1))
        && !features.contains(&MemoryManagementMetadataV1)
    {
        return false;
    }
    let mut remaining = &features[required.len()..];
    for optional in [
        CognitionDelegationV1,
        ConversationContextV1,
        DialogueProgressV1,
        ConversationTransferV1,
        ProviderControlsV1,
        ProactivityControlsV1,
        ConversationSourcesV1,
        X11LossV1,
        MemoryManagementMetadataV1,
        OwnerDiagnosticsV1,
        WaylandOwnerLocationV1,
        MemoryConfidenceV1,
        WorkspaceContextV1,
        MemoryTypedV1,
        PlanRepairV1,
        ConversationCompactionV1,
        AgentTaskProgressV1,
        ProjectNoticesV1,
        TerminalHostNoticesV1,
        PlanValidationNoticesV1,
        RetainedPlanReportsV1,
        PlanReportRetentionV1,
        PlanReportReleaseV1,
        PlanRecoveryV1,
        PlanReportRecoveryV1,
        TransferredDialogueHistoryV1,
        PlanNodePreparationV1,
        PlanPreparedGoalEvidenceV1,
        PlanRepairEvidenceV1,
        PlanReportProcedureV1,
        WorkPoseV1,
        LocalCalmIdleV1,
    ] {
        if remaining.first() == Some(&optional) {
            remaining = &remaining[1..];
        }
    }
    remaining.is_empty()
}
/// A completed user/assistant exchange carried in a particular outgoing request.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HistorySource {
    pub turn_id: String,
    pub user: String,
    pub assistant: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationAction {
    Inspect,
    New,
    Pause,
    Resume,
    Clear,
    RevokeSelection,
}

pub fn valid_conversation_transfer_code(code: &str) -> bool {
    valid_transfer_code(code)
}

pub fn valid_transfer_code(code: &str) -> bool {
    code.len() == 32
        && code
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub const MAX_HANDOFF_TITLE: usize = 256;
pub const MAX_HANDOFF_GOAL: usize = 4096;
/// One approved handoff. The host opens its own task composer prefilled with
/// this; the user still chooses repository, provider and validation and
/// creates the task there. Nothing here starts an agent.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentHandoff {
    pub operation_id: String,
    pub context: ContextRef,
    pub title: String,
    pub goal: String,
}
/// Review data for a separately explicit existing PlanApproveSelected action.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreparedPlanNode {
    pub selection_id: String,
    pub proposal_id: String,
    pub title: String,
    pub goal: String,
}

pub fn valid_prepared_plan_node(node: &PreparedPlanNode) -> bool {
    identifier(&node.selection_id)
        && identifier(&node.proposal_id)
        && notice_text(&node.title, MAX_HANDOFF_TITLE)
        && !node.title.contains('\n')
        && notice_text(&node.goal, MAX_HANDOFF_GOAL)
}

/// Validate the bounded reply before exposing or approving a prepared node.
/// Matching it against the exact pending request remains the consumer's job.
pub fn valid_plan_node_preparation_result(reply: &Reply) -> bool {
    let Reply::PlanNodePreparationResult {
        request_id,
        context,
        plan_id,
        node_id,
        evidence_digest,
        status,
        prepared,
    } = reply
    else {
        return false;
    };
    identifier(request_id)
        && valid_context(context)
        && identifier(plan_id)
        && !node_id.trim().is_empty()
        && node_id.len() <= 192
        && !node_id.chars().any(char::is_control)
        && digest_hex(evidence_digest)
        && identifier(status)
        && if status == "plan_node_prepared" {
            prepared.as_ref().is_some_and(valid_prepared_plan_node)
        } else {
            prepared.is_none()
        }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum HandoffOutcome {
    ComposerOpened,
    /// The user closed the composer without creating a task.
    ComposerClosed,
    /// The host created this task from the handoff (its own stable task id).
    TaskCreated {
        agent_task_id: String,
    },
    /// Agent tasks are disabled or busy here; nothing was opened.
    Unavailable {
        reason: String,
    },
}
/// Mirrors the host task runtime's own lifecycle; reported, never commanded.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentTaskState {
    Created,
    Starting,
    Working,
    WaitingForApproval,
    WaitingForHuman,
    ReadyForReview,
    Completed,
    Failed,
    Cancelled,
    Archived,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentValidation {
    NotRun,
    Running,
    Passed,
    Failed,
    Inconclusive,
    Cancelled,
}
pub fn valid_handoff(h: &AgentHandoff) -> bool {
    identifier(&h.operation_id)
        && valid_context(&h.context)
        && notice_text(&h.title, MAX_HANDOFF_TITLE)
        && !h.title.contains('\n')
        && notice_text(&h.goal, MAX_HANDOFF_GOAL)
}
pub const MAX_PROPOSAL_VALUE: usize = 1024;
pub const MAX_GOALS_LISTED: usize = 32;
/// What an approved proposal does. The approval is the user's exact review:
/// the digest covers this change, the proposal id and the origin context.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProposalChange {
    /// Tell the user once when this task's current or next run finishes.
    /// Only lets Eva notice and tell; it runs nothing.
    WatchTask {
        task_ref: String,
        notify_on: Vec<TaskStatus>,
        expires_at_ms: u64,
    },
    /// Hand a task to this host's agent task composer (negotiated
    /// `CognitionDelegationV1` only). Approval opens the composer prefilled; the
    /// user still creates the task there. Approval also watches that task.
    AgentTask { title: String, goal: String },
    /// Save one memory entry, or correct the existing entry `supersedes`.
    Remember {
        scope: MemoryScope,
        key: String,
        value: String,
        /// `note`, `preference`, `project_knowledge`, `experience` or `procedure`.
        memory_kind: String,
        supersedes: Option<i64>,
        source_refs: Vec<String>,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CognitionProposal {
    pub proposal_id: String,
    pub digest: String,
    /// The context it was proposed in; approval must name this exact context.
    pub context: ContextRef,
    pub change: ProposalChange,
    pub explanation: String,
}
/// An active goal, shown so the user can see and stop it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GoalView {
    pub goal_id: String,
    pub task_ref: String,
    pub notify_on: Vec<TaskStatus>,
    pub expires_at_ms: u64,
    /// `explicit` or `approved_suggestion`.
    pub origin: String,
}
fn digest_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
fn terminal_status(s: &TaskStatus) -> bool {
    matches!(
        s,
        TaskStatus::Failed | TaskStatus::NeedsReview | TaskStatus::Succeeded
    )
}
fn task_ref_ok(r: &str) -> bool {
    r.strip_prefix("task:").is_some_and(identifier)
}
/// Hosts check every received proposal; an invalid one is dropped, never shown.
pub fn valid_proposal(p: &CognitionProposal) -> bool {
    identifier(&p.proposal_id)
        && digest_hex(&p.digest)
        && valid_context(&p.context)
        && notice_text(&p.explanation, MAX_NOTICE_EXPLANATION)
        && match &p.change {
            ProposalChange::WatchTask {
                task_ref,
                notify_on,
                ..
            } => {
                task_ref_ok(task_ref)
                    && !notify_on.is_empty()
                    && notify_on.len() <= 3
                    && notify_on.iter().all(terminal_status)
            }
            ProposalChange::AgentTask { title, goal } => {
                notice_text(title, MAX_HANDOFF_TITLE)
                    && !title.contains('\n')
                    && notice_text(goal, MAX_HANDOFF_GOAL)
            }
            ProposalChange::Remember {
                scope,
                key,
                value,
                memory_kind,
                supersedes,
                source_refs,
            } => {
                valid_scope(scope)
                    && identifier(key)
                    && notice_text(value, MAX_PROPOSAL_VALUE)
                    && matches!(
                        memory_kind.as_str(),
                        "note" | "preference" | "project_knowledge" | "experience" | "procedure"
                    )
                    && supersedes.is_none_or(|id| id > 0)
                    && source_refs.len() <= MAX_NOTICE_EVIDENCE
                    && source_refs.iter().all(|r| notice_ref(r))
            }
        }
}
pub fn valid_goal(g: &GoalView) -> bool {
    identifier(&g.goal_id)
        && task_ref_ok(&g.task_ref)
        && !g.notify_on.is_empty()
        && g.notify_on.len() <= 3
        && g.notify_on.iter().all(terminal_status)
        && matches!(g.origin.as_str(), "explicit" | "approved_suggestion")
}
pub const MAX_NOTICE_TEXT: usize = 2048;
pub const MAX_NOTICE_EXPLANATION: usize = 512;
pub const MAX_NOTICE_OFFER: usize = 768;
pub const MAX_NOTICE_EVIDENCE: usize = 8;
/// One proactive notice from a background cognitive turn that passed the local
/// commit check. It is generated for the receiving host's current context; an
/// offer is a label for something not executed. Nothing here grants authority.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    pub notice_id: String,
    pub context: ContextRef,
    /// Notice subject, either task:<id> or an opted-in local project:<id>.
    pub task_ref: String,
    /// Decision mode, e.g. `report_status` or `offer_help`.
    pub mode: String,
    pub text: String,
    /// "Why am I seeing this": one or two sentences.
    pub explanation: String,
    pub evidence_refs: Vec<String>,
    pub offer: Option<String>,
}
fn notice_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(|c| c.is_control() && c != '\n')
}
fn notice_ref(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 192
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}
/// Identifies notices whose authority follows an exact transferred plan context.
pub fn is_plan_validation_notice(n: &Notice) -> bool {
    n.evidence_refs
        .iter()
        .any(|reference| reference.starts_with("evt:plan-validation:"))
}
/// Hosts check every received notice; an invalid one is dropped, never shown.
pub fn valid_notice(n: &Notice) -> bool {
    let scoped_project = n.task_ref.strip_prefix("project:").is_some_and(|project| {
        n.context.project_id.as_deref() == Some(project)
            && n.mode == "report_status"
            && n.offer.is_none()
    });
    let observed_host = n.task_ref.strip_prefix("host:").is_some_and(identifier)
        && n.mode == "report_status"
        && n.offer.is_none();
    identifier(&n.notice_id)
        && valid_context(&n.context)
        && (task_ref_ok(&n.task_ref) || scoped_project || observed_host)
        && identifier(&n.mode)
        && notice_text(&n.text, MAX_NOTICE_TEXT)
        && notice_text(&n.explanation, MAX_NOTICE_EXPLANATION)
        && n.evidence_refs.len() <= MAX_NOTICE_EVIDENCE
        && n.evidence_refs.iter().all(|r| notice_ref(r))
        && n.offer
            .as_deref()
            .is_none_or(|o| notice_text(o, MAX_NOTICE_OFFER))
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostMetadata {
    Focus {
        focused: bool,
    },
    Input {
        active: bool,
        selecting: bool,
    },
    Geometry {
        revision: u64,
        viewport: Rect,
        candidates: Vec<Rect>,
        exclusions: Vec<Rect>,
    },
    ContextObserved {
        context: ContextRef,
    },
}
impl HostMetadata {
    pub fn into_request(self) -> Request {
        match self {
            Self::Focus { focused } => Request::Focus { focused },
            Self::Input { active, selecting } => Request::Input { active, selecting },
            Self::Geometry {
                revision,
                viewport,
                candidates,
                exclusions,
            } => Request::Geometry {
                revision,
                viewport,
                candidates,
                exclusions,
            },
            Self::ContextObserved { context } => Request::ContextObserved { context },
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    FollowMe,
    StayHere,
    Hidden,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
pub enum AudioState {
    Idle,
    Connecting,
    Listening,
    Thinking,
    Speaking,
    Cancelling,
    Stopped,
    Error,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Running,
    NeedsReview,
    Succeeded,
    Failed,
    Unknown,
}
/// A presentation hint for the exact host context that reported the task.
/// Never grants residence, approves work or creates an execution receipt.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkPose {
    pub context: ContextRef,
    pub status: TaskStatus,
}

impl TaskStatus {
    pub fn matches_pose(self, pose: &str) -> bool {
        matches!(
            (self, pose),
            (Self::Running | Self::NeedsReview, "look_at")
                | (Self::Failed, "guard_failure")
                | (Self::Succeeded, "celebrate_briefly")
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct VoiceLease {
    pub source_id: String,
    pub session_id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContextRef {
    pub host_id: String,
    pub pane_id: String,
    pub task_id: Option<String>,
    pub project_id: Option<String>,
    pub revision: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
pub enum DialoguePhase {
    WaitingProvider,
    UsingTool { name: String },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SelectionEvidence {
    pub context: ContextRef,
    pub text: String,
    pub consent_id: String,
    pub source_event_id: String,
    pub captured_at_ms: u64,
}
pub fn valid_context(c: &ContextRef) -> bool {
    identifier(&c.host_id)
        && identifier(&c.pane_id)
        && c.task_id.as_ref().is_none_or(|s| identifier(s))
        && c.project_id.as_ref().is_none_or(|s| identifier(s))
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum MemoryScope {
    Global,
    Project(String),
    Task(String),
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryChange {
    Put {
        scope: MemoryScope,
        key: String,
        value: String,
        source_event_id: String,
        expected_revision: Option<u64>,
        expires_at: Option<u64>,
    },
    Delete {
        id: i64,
        expected_revision: u64,
    },
    SetConfidence {
        id: i64,
        expected_revision: u64,
        confidence_permille: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        half_life_ms: Option<u64>,
    },
    Clear {
        scope: MemoryScope,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryEntry {
    pub id: i64,
    pub scope: MemoryScope,
    pub key: String,
    pub value: String,
    pub source_event_id: String,
    pub consent_status: String,
    pub revision: u64,
    pub created_at: u64,
    pub expires_at: Option<u64>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryManagementKind {
    Note,
    Preference,
    ProjectKnowledge,
    Experience,
    Procedure,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryManagementOrigin {
    User,
    EvaSuggestion,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryManagementMetadata {
    pub kind: MemoryManagementKind,
    pub origin: MemoryManagementOrigin,
    /// Opaque evidence identifiers. This list contains no evidence text.
    pub source_refs: Vec<String>,
    /// Unix milliseconds, absent when the edit predates timestamp tracking.
    pub updated_at: Option<u64>,
    /// User-assessed confidence, emitted only with `MemoryConfidenceV1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<MemoryConfidence>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryConfidence {
    pub permille: u16,
    /// Unix milliseconds of the explicit user assessment.
    pub assessed_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_life_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_permille: Option<u16>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryManagementEntry {
    pub entry: MemoryEntry,
    /// Absent if metadata for the listed revision is no longer available.
    pub metadata: Option<MemoryManagementMetadata>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MemoryReview {
    pub id: u64,
    pub digest: String,
    pub change: MemoryChange,
    pub generation: u64,
    /// Exact reviewed body for a confidence change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<MemoryEntry>,
}
pub fn valid_scope(s: &MemoryScope) -> bool {
    match s {
        MemoryScope::Global => true,
        MemoryScope::Project(id) | MemoryScope::Task(id) => identifier(id),
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskScopeInfo {
    pub task_id: String,
    pub project_id: Option<String>,
    pub owner_host_id: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OwnerWaitReason {
    AwaitingRelease,
    Disconnected,
}

/// Display-only location from the trusted desktop. Workspace numbers are
/// one-based. No window handle, process identity or authority is carried.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OwnerLocation {
    pub workspaces: Vec<u8>,
    pub output: Option<String>,
}

impl OwnerLocation {
    pub fn valid(&self) -> bool {
        (!self.workspaces.is_empty() || self.output.is_some())
            && self.workspaces.len() <= 32
            && self.workspaces.iter().all(|index| (1..=32).contains(index))
            && self.workspaces.windows(2).all(|pair| pair[0] < pair[1])
            && self
                .output
                .as_deref()
                .is_none_or(|label| label.len() <= 80 && identifier(label))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub protocol_version: u16,
    pub event_id: String,
    pub source_id: String,
    pub source_seq: u64,
    pub boot_id: String,
    pub session_id: String,
    pub body: Request,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    MemoryScopes {
        after: Option<String>,
    },
    TaskScopes {
        after: Option<String>,
    },
    TaskSharePropose {
        task_id: String,
        target_host_id: String,
    },
    TaskShareApprove {
        review_id: String,
        digest: String,
    },
    MemoryScopeReviewRequested {
        context: ContextRef,
        scope: MemoryScope,
    },
    MemoryScopeApprove {
        context: ContextRef,
        review_id: String,
        digest: String,
    },
    Withdraw,
    WithdrawIntent {
        connection_nonce: String,
        intent: u64,
        previous_token: Option<Token>,
    },
    ResumeWithdrawal {
        connection_nonce: String,
        intent: u64,
    },
    ActivateHost {
        connection_nonce: String,
    },
    HostMetadata {
        connection_nonce: String,
        admission_epoch: u64,
        metadata: HostMetadata,
    },
    DesktopHello,
    VoiceContext {
        session_id: String,
        include_global_memory: bool,
    },
    ProfileName {
        name: String,
    },
    Comfort {
        quiet: bool,
        night: bool,
    },
    VoiceAcquire {
        session_id: String,
    },
    VoiceRelease {
        session_id: String,
    },
    ContextObserved {
        context: ContextRef,
    },
    WorkspaceContextBegin {
        context: ContextRef,
        packet_id: String,
        conversation: String,
        revision: u64,
        bytes: usize,
        digest: String,
    },
    WorkspaceContextChunk {
        context: ContextRef,
        packet_id: String,
        index: u32,
        text: String,
    },
    WorkspaceContextReview {
        context: ContextRef,
        packet_id: String,
    },
    WorkspaceContextCancel {
        context: ContextRef,
        packet_id: String,
    },
    DialogueStartWorkspace {
        turn_id: String,
        context: ContextRef,
        text: String,
        packet_id: String,
        review_id: String,
        digest: String,
    },
    ContextAccessRequested {
        context: ContextRef,
        text: String,
        source_event_id: String,
        captured_at_ms: u64,
    },
    ContextAccessGranted {
        context: ContextRef,
        consent_id: String,
    },
    MemoryUse {
        context: ContextRef,
        scopes: Vec<MemoryScope>,
    },
    MemoryList {
        context: ContextRef,
        scope: MemoryScope,
        query: String,
        before_id: Option<i64>,
    },
    MemoryPropose {
        context: ContextRef,
        change: MemoryChange,
    },
    /// User-authored typed memory, still requiring its exact returned review.
    MemoryProposeTyped {
        context: ContextRef,
        change: MemoryChange,
        kind: MemoryManagementKind,
    },
    MemoryApprove {
        context: ContextRef,
        review_id: u64,
        digest: String,
    },
    MemoryCancel {
        review_id: u64,
    },
    MemoryPause {
        paused: bool,
    },
    DialogueStart {
        turn_id: String,
        context: ContextRef,
        text: String,
        approved_selection: Option<SelectionEvidence>,
    },
    DialogueStartRouted {
        turn_id: String,
        context: ContextRef,
        text: String,
        approved_selection: Option<SelectionEvidence>,
        role: provider::ModelRole,
    },
    ProviderInspect {},
    ProviderSetMode {
        mode: provider::CloudMode,
    },
    ProviderCheck {
        role: provider::ModelRole,
        live: bool,
    },
    ConversationControl {
        context: ContextRef,
        action: ConversationAction,
    },
    /// Extend consent for the exact currently reviewed selection to this conversation.
    ConversationSelectionGrant {
        context: ContextRef,
        consent_id: String,
    },
    ConversationTransferExport {
        context: ContextRef,
    },
    ConversationTransferImport {
        context: ContextRef,
        code: String,
    },
    ConversationTransferRevoke {
        context: ContextRef,
    },
    DialogueCancel {
        turn_id: String,
    },
    DialogueDisplayed {
        turn_id: String,
    },
    /// One explicit page request. `before` is an opaque cursor from the previous page.
    DialogueHistory {
        request_id: u64,
        context: ContextRef,
        scope: history::Scope,
        before: Option<String>,
    },
    /// Ask Eva, through the coordinator, for its latest retained spoken reply
    /// and turn it into an ordinary exact-change memory review for `scope`.
    VoiceTextReview {
        request_id: u64,
        context: ContextRef,
        scope: MemoryScope,
    },
    /// Ask Eva to drop every retained spoken reply now.
    VoiceTextForget {
        request_id: u64,
        context: ContextRef,
    },
    /// The host actually showed this notice (negotiated `CognitionNoticeV1`).
    CognitionNoticeDisplayed {
        notice_id: String,
    },
    /// The user dismissed this notice; the coordinator quiets that cause longer.
    CognitionNoticeDismissed {
        notice_id: String,
    },
    /// Explicit work-card control for model-initiated suggestions.
    ProactivityControl {
        context: ContextRef,
        action: ProactivityAction,
    },
    /// The user approved the exact proposal shown (negotiated `CognitionProposalV1`).
    CognitionProposalApprove {
        proposal_id: String,
        context: ContextRef,
        digest: String,
    },
    CognitionProposalDecline {
        proposal_id: String,
    },
    /// Explicit button: watch the task of this exact current context.
    WatchTask {
        context: ContextRef,
    },
    GoalCancel {
        goal_id: String,
    },
    /// Goals visible to this exact current context.
    GoalList {
        context: ContextRef,
    },
    /// Explicitly save a dependency plan for the current project and host.
    PlanCreate {
        context: ContextRef,
        plan_json: String,
    },
    /// Scoped metadata for the current desktop work-card context.
    PlanCatalog {
        context: ContextRef,
    },
    PlanRead {
        context: ContextRef,
        plan_id: String,
    },
    /// Explicit detailed evidence review for clients adopting proof pagination.
    PlanReview {
        context: ContextRef,
        plan_id: String,
    },
    /// Bounded proof for the unchanged observed read-only evidence digest.
    PlanProofRead {
        context: ContextRef,
        plan_id: String,
        digest: String,
        offset: u32,
    },
    /// The first page identifies the complete failure snapshot. Each continuation pins it.
    PlanRepairProofRead {
        context: ContextRef,
        plan_id: String,
        digest: String,
        offset: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repair_snapshot: Option<String>,
    },
    /// Persist this exact reviewed verified plan report without replaying work.
    PlanReportSeal {
        context: ContextRef,
        plan_id: String,
        evidence_digest: String,
    },
    /// Read immutable compact UTF-8 JSON by byte offset and pinned report digest.
    PlanReportRead {
        context: ContextRef,
        plan_id: String,
        offset: u32,
        report_digest: Option<String>,
    },
    /// Page the exact scoped explicitly retained report grants.
    PlanReportCatalog {
        context: ContextRef,
        offset: u32,
        catalog_digest: Option<String>,
    },
    /// Review a reusable procedure from the exact retained report and project.
    PlanReportProcedureReview {
        context: ContextRef,
        plan_id: String,
        report_digest: String,
    },
    /// Review release of the exact durable retained report grant.
    PlanReportReleasePreview {
        context: ContextRef,
        plan_id: String,
    },
    /// Remove only the exact scoped retained grant approved by the release digest.
    PlanReportRelease {
        context: ContextRef,
        plan_id: String,
        release_digest: String,
    },
    /// Preview explicit retention of the exact sealed report during retirement.
    PlanReportRetentionPreview {
        context: ContextRef,
        plan_id: String,
    },
    /// Confirm only the fresh combined retirement and report-retention digest.
    PlanRetireRetainingReport {
        context: ContextRef,
        plan_id: String,
        retention_digest: String,
    },
    /// Retire this exact reviewed plan and release only settled owner proof.
    PlanRetire {
        context: ContextRef,
        plan_id: String,
        digest: String,
    },
    PlanReportRecoveryExport {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        report_digest: String,
        catalog_digest: String,
    },
    PlanReportRecoveryCancel {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        report_digest: String,
        catalog_digest: String,
    },
    PlanReportRecoveryClaim {
        request_id: String,
        context: ContextRef,
        code: String,
    },
    /// Explicitly issue a durable ticket for this reviewed active plan.
    PlanRecoveryExport {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        evidence_digest: String,
    },
    PlanRecoveryCancel {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        evidence_digest: String,
    },
    PlanRecoveryClaim {
        request_id: String,
        context: ContextRef,
        code: String,
    },
    /// Explicit one-use control transfer to an authenticated current pane.
    PlanTransferExport {
        context: ContextRef,
        plan_id: String,
        evidence_digest: String,
        receiver: ContextRef,
    },
    PlanTransferClaim {
        context: ContextRef,
        code: String,
    },
    /// Explicitly prepare a repair proposal from this exact reviewed plan proof.
    /// Preparation grants no handoff, Provider call, or task execution authority.
    PlanRepairPropose {
        context: ContextRef,
        plan_id: String,
        node_id: String,
        evidence_digest: String,
    },
    /// Prepare a proposal from the exact failed validation receipt in the review.
    PlanRepairProposeReviewed {
        context: ContextRef,
        plan_id: String,
        node_id: String,
        evidence_digest: String,
        repair_digest: String,
    },
    /// Prepare review data for one exact ready node. This is not approval.
    PlanPrepareNode {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        node_id: String,
        evidence_digest: String,
    },
    /// Bind this exact reviewed handoff proposal to a ready node on approval.
    PlanSelect {
        context: ContextRef,
        plan_id: String,
        node_id: String,
        proposal_id: String,
        digest: String,
    },
    /// Stage a selection for the exact observed plan and task proposal.
    PlanSelectReviewed {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        node_id: String,
        proposal_id: String,
        proposal_digest: String,
        evidence_digest: String,
    },
    /// Explicitly approve a selection acknowledged by the coordinator.
    PlanApproveSelected {
        context: ContextRef,
        selection_id: String,
    },
    /// What happened to a handoff this host received (negotiated `CognitionDelegationV1`).
    AgentHandoffReceipt {
        operation_id: String,
        outcome: HandoffOutcome,
    },
    /// The latest state of the task created from a handoff, as the host's task
    /// runtime reports it. Sent on change and again after reconnecting.
    AgentTaskStatus {
        operation_id: String,
        agent_task_id: String,
        state: AgentTaskState,
        validation: AgentValidation,
    },
    /// Host-confirmed native progress. Repeated cursors are liveness heartbeats.
    AgentTaskProgress {
        operation_id: String,
        agent_task_id: String,
        runtime_id: String,
        epoch: u64,
        sequence: u64,
    },
    /// Same-UID local plan review/retirement, with no host or device authority.
    OperatorHello,
    EvaHello,
    Audio {
        turn_id: String,
        state: AudioState,
        generated_samples: u64,
        played_samples: Option<u64>,
        interrupted: bool,
    },
    SessionLock {
        locked: bool,
    },
    Resume,
    Appearance {
        skin: String,
        motion: String,
    },
    TaskObservation {
        task_id: String,
        context_revision: u64,
        status: TaskStatus,
    },
    Hello {
        host: Host,
    },
    HelloWithFeatures {
        host: Host,
        features: Vec<HostFeature>,
    },
    CompositorHello {
        host: Host,
    },
    X11LossClaim {
        window_xid: u32,
    },
    X11LossObserver {
        observer_generation: String,
    },
    X11LossEnrollment {
        challenge: String,
        binding: Option<x11_loss::X11SurfaceBinding>,
    },
    X11LossConfirmation {
        receipt: x11_loss::X11LossReceipt,
    },
    LocatePreviousOwner {
        revision: u64,
    },
    /// Reply only on the authenticated, opted-in desktop observer connection.
    X11PreviousOwnerLocated {
        request_id: String,
        binding_id: String,
        location: Option<OwnerLocation>,
    },
    WaylandOwnerBound {
        challenge: String,
    },
    WaylandPreviousOwnerLocated {
        request_id: String,
        binding_id: String,
        location: Option<OwnerLocation>,
    },
    Prepared {
        epoch: u64,
    },
    Retired {
        token: Token,
        presentation_serial: u64,
    },
    Presented {
        token: Token,
    },
    Recall,
    Focus {
        focused: bool,
    },
    Presence {
        mode: Presence,
    },
    Geometry {
        revision: u64,
        viewport: Rect,
        candidates: Vec<Rect>,
        exclusions: Vec<Rect>,
    },
    Input {
        active: bool,
        selecting: bool,
    },
    Resync,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlanNodeCounts {
    pub ready: u32,
    pub blocked: u32,
    pub in_flight: u32,
    pub completed: u32,
    pub failed: u32,
    pub cancelled: u32,
    pub unknown: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PlanCatalogEntry {
    pub plan_id: String,
    pub label: String,
    pub origin: ContextRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<ContextRef>,
    pub node_count: u32,
    pub state: String,
    pub counts: Option<PlanNodeCounts>,
    pub retirable: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanReportRecoveryAction {
    Export,
    Cancel,
    Claim,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanRecoveryAction {
    Export,
    Cancel,
    Claim,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanReportAction {
    Seal,
    PreviewRetention,
    RetireRetaining,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanReportReleaseAction {
    Preview,
    Release,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RetainedPlanReportEntry {
    pub plan_id: String,
    pub label: Option<String>,
    pub report_digest: String,
    pub available: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PlanReceiptView {
    pub executor: String,
    pub reference: String,
    pub verified: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PlanOperationProof {
    pub origin: ContextRef,
    pub task_id: Option<String>,
    pub owner_state: String,
    pub report_revision: u64,
    pub receipt: Option<PlanReceiptView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PlanNodeView {
    pub node_id: String,
    pub operation_id: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<PlanOperationProof>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PreparedGoalVerdict {
    Awaiting,
    Matched,
    Mismatch,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreparedGoalCheck {
    pub node_id: String,
    pub operation_id: String,
    pub verdict: PreparedGoalVerdict,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlanRepairFailure {
    pub node_id: String,
    pub operation_id: String,
    pub repair_digest: String,
    pub validation_attempt: u64,
    pub exit_code: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    OperatorAccepted {
        boot_id: String,
        session_id: String,
    },
    PlanCatalog {
        context: ContextRef,
        plans: Vec<PlanCatalogEntry>,
    },
    PlanCatalogResult {
        context: ContextRef,
        status: String,
    },
    PlanProofPage {
        plan_id: String,
        context: ContextRef,
        digest: String,
        offset: u32,
        nodes: Vec<PlanNodeView>,
        next_offset: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepared_goal_checks: Option<Vec<PreparedGoalCheck>>,
    },
    PlanRepairProofPage {
        plan_id: String,
        context: ContextRef,
        digest: String,
        offset: u32,
        nodes: Vec<PlanNodeView>,
        next_offset: Option<u32>,
        repair_snapshot: String,
        repair_failures: Vec<PlanRepairFailure>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prepared_goal_checks: Option<Vec<PreparedGoalCheck>>,
    },
    PlanReportRecoveryOffer {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        report_digest: String,
        code: String,
    },
    PlanReportRecoveryResult {
        request_id: String,
        context: ContextRef,
        plan_id: Option<String>,
        action: PlanReportRecoveryAction,
        status: String,
    },
    PlanRecoveryOffer {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        code: String,
    },
    PlanRecoveryResult {
        request_id: String,
        context: ContextRef,
        plan_id: Option<String>,
        action: PlanRecoveryAction,
        status: String,
    },
    PlanTransferOffer {
        context: ContextRef,
        plan_id: String,
        receiver: ContextRef,
        code: Option<String>,
        expires_in_ms: u64,
        status: String,
    },
    PlanTransferResult {
        context: ContextRef,
        code: String,
        plan_id: Option<String>,
        status: String,
    },
    PlanControlTransferred {
        context: ContextRef,
        plan_id: String,
        receiver: ContextRef,
    },
    PlanNodePreparationResult {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        node_id: String,
        evidence_digest: String,
        status: String,
        prepared: Option<PreparedPlanNode>,
    },
    PlanSelectionResult {
        request_id: String,
        context: ContextRef,
        plan_id: String,
        node_id: String,
        proposal_id: String,
        proposal_digest: String,
        evidence_digest: String,
        selection_id: Option<String>,
        status: String,
    },
    PlanApprovalResult {
        context: ContextRef,
        selection_id: String,
        proposal_id: Option<String>,
        status: String,
    },
    /// Scoped failure for a negotiated desktop report request.
    PlanReportResult {
        context: ContextRef,
        plan_id: Option<String>,
        offset: u32,
        status: String,
    },
    PlanReportCatalogPage {
        context: ContextRef,
        offset: u32,
        catalog_digest: String,
        reports: Vec<RetainedPlanReportEntry>,
        next_offset: Option<u32>,
    },
    PlanReportReleaseReview {
        context: ContextRef,
        plan_id: String,
        report_digest: String,
        release_digest: String,
    },
    PlanReportReleaseResult {
        context: ContextRef,
        plan_id: String,
        action: PlanReportReleaseAction,
        status: String,
    },
    RetainedPlanReportReleased {
        context: ContextRef,
        plan_id: String,
        report_digest: String,
    },
    PlanReportChangeResult {
        context: ContextRef,
        plan_id: String,
        action: PlanReportAction,
        status: String,
    },
    PlanReportRetentionReview {
        plan_id: String,
        context: ContextRef,
        report_digest: String,
        retention_digest: String,
        retirement_digest: String,
    },
    PlanReportPage {
        plan_id: String,
        context: ContextRef,
        digest: String,
        offset: u32,
        data: String,
        next_offset: Option<u32>,
    },
    PlanResult {
        plan_id: Option<String>,
        status: String,
    },
    PlanView {
        plan_id: String,
        context: ContextRef,
        plan_json: String,
        nodes: Vec<PlanNodeView>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence_digest: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retirement_digest: Option<String>,
    },

    X11LossEnroll {
        offer: x11_loss::X11Enrollment,
    },
    X11LossRetain {
        binding_id: Option<String>,
    },
    X11LossDisarm {
        binding_id: String,
    },
    /// Addressed only to the registered desktop observer for this binding.
    X11LocatePreviousOwner {
        request_id: String,
        binding_id: String,
    },
    /// Only the authenticated native desktop receives the expected kernel peer.
    WaylandOwnerExpect {
        challenge: String,
        uid: u32,
        pid: u32,
        start_ticks: u64,
        expires_at_ns: u64,
    },
    /// Only the current admitted native host receives the opaque challenge.
    WaylandOwnerRegister {
        challenge: String,
        expires_at_ns: u64,
    },
    WaylandLocatePreviousOwner {
        request_id: String,
        binding_id: String,
    },
    HostAccepted {
        boot_id: String,
        companion_id: String,
        session_id: String,
        features: Vec<HostFeature>,
        connection_nonce: String,
    },
    HostActivated {
        connection_nonce: String,
        host_id: String,
        incarnation: u64,
        surface_id: String,
        admission_epoch: u64,
    },
    WithdrawalReady {
        connection_nonce: String,
        host_id: String,
        incarnation: u64,
        surface_id: String,
        intent: u64,
        retired_token: Option<Token>,
    },
    WithdrawalResumed {
        connection_nonce: String,
        admission_epoch: u64,
        host_id: String,
        incarnation: u64,
        surface_id: String,
        intent: u64,
        retired_token: Option<Token>,
    },
    MemoryScopes {
        scopes: Vec<MemoryScope>,
        next_after: Option<String>,
    },
    TaskScopes {
        scopes: Vec<TaskScopeInfo>,
        next_after: Option<String>,
    },
    OperationResult {
        operation: String,
        status: String,
    },
    TaskShareReview {
        review_id: String,
        digest: String,
        task_id: String,
        project_id: Option<String>,
        owner_host_id: String,
        target_host_id: String,
        target_incarnation: u64,
    },
    MemoryScopeReview {
        context: ContextRef,
        scope: MemoryScope,
        review_id: String,
        digest: String,
    },
    WithdrawalAccepted {
        host_id: String,
        incarnation: u64,
    },
    RetirementAccepted {
        token: Token,
    },
    VoiceReleased {
        session_id: String,
    },
    VoiceContext {
        session_id: String,
        companion_id: String,
        profile_revision: u64,
        name: String,
        global_memory: Vec<MemoryEntry>,
        memory_status: String,
    },
    ProfileName {
        name: String,
    },
    Comfort {
        quiet: bool,
        night: bool,
    },
    OperationError {
        operation: String,
        reason: String,
    },
    VoicePermit {
        session_id: String,
        granted: bool,
    },
    WorkspaceContextProgress {
        context: ContextRef,
        packet_id: String,
        next_index: u32,
        received_bytes: usize,
    },
    WorkspaceContextReview {
        context: ContextRef,
        packet_id: String,
        conversation: String,
        revision: u64,
        review_id: String,
        digest: String,
        material_count: usize,
        text_bytes: usize,
    },
    ContextAccessReview {
        evidence: SelectionEvidence,
    },
    MemoryList {
        context: ContextRef,
        scope: MemoryScope,
        entries: Vec<MemoryEntry>,
        next_before_id: Option<i64>,
        paused: bool,
    },
    /// Replies to `MemoryList` only for hosts that negotiated management metadata.
    MemoryListWithMetadata {
        context: ContextRef,
        scope: MemoryScope,
        entries: Vec<MemoryManagementEntry>,
        next_before_id: Option<i64>,
        paused: bool,
    },
    MemoryReview {
        context: ContextRef,
        review: MemoryReview,
    },
    MemoryTypedReview {
        context: ContextRef,
        kind: MemoryManagementKind,
        review: MemoryReview,
    },
    MemoryResult {
        review_id: Option<u64>,
        status: String,
    },
    Dialogue {
        turn_id: String,
        context: ContextRef,
        status: String,
        reply: Option<String>,
    },
    DialogueProgress {
        turn_id: String,
        context: ContextRef,
        phase: DialoguePhase,
    },
    ProviderState {
        view: provider::ProviderView,
    },
    ProviderCheckResult {
        view: provider::ConnectionTestView,
    },
    /// Metadata about the selected conversation and the exact history used in a turn.
    ConversationContext {
        context: ContextRef,
        conversation_id: String,
        paused: bool,
        selection_expires_in_ms: Option<u64>,
        turn_id: Option<String>,
        used_turn_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        used_turns: Vec<HistorySource>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        used_compacted_turn_ids: Vec<String>,
    },
    ConversationTransfer {
        context: ContextRef,
        status: String,
        code: Option<String>,
    },
    DialogueHistory {
        request_id: u64,
        context: ContextRef,
        scope: history::Scope,
        status: String,
        entries: Vec<history::Entry>,
        next_before: Option<String>,
    },
    /// Outcome of a voice text request. A ready review arrives separately as
    /// `MemoryReview` and still needs explicit approval.
    VoiceText {
        request_id: u64,
        status: String,
    },
    /// Sent to negotiated hosts when the desktop locks or becomes unknown.
    /// A host must clear every displayed history page.
    DialogueHistoryWithdrawn {
        reason: String,
    },
    /// Sent only to hosts that negotiated `CognitionNoticeV1`.
    CognitionNotice {
        notice: Notice,
    },
    /// Clear every displayed notice (desktop locked or unknown).
    CognitionNoticeWithdrawn {
        reason: String,
    },
    /// Clear one proactive notice while leaving requested task receipts intact.
    CognitionNoticeRevoked {
        notice_id: String,
    },
    ProactivityState {
        context: ContextRef,
        view: ProactivityView,
    },
    /// A reviewable suggestion for this host's context (negotiated `CognitionProposalV1`).
    CognitionProposal {
        proposal: CognitionProposal,
    },
    /// Outcome of an approval, decline, watch or cancel. Never implies more than
    /// its status: `goal_active`, `remembered`, `declined`, `goal_cancelled`, or a reason.
    CognitionProposalResult {
        proposal_id: Option<String>,
        status: String,
    },
    /// Active goals visible to `context` (newest first, bounded).
    Goals {
        context: ContextRef,
        goals: Vec<GoalView>,
    },
    /// Open the task composer prefilled (negotiated `CognitionDelegationV1`).
    AgentHandoff {
        handoff: AgentHandoff,
    },
    Accepted {
        boot_id: String,
        companion_id: String,
        session_id: String,
    },
    Rejected {
        reason: String,
    },
    Prepare {
        epoch: u64,
    },
    Revoke {
        token: Token,
    },
    Grant {
        token: Token,
        revision: u64,
    },
    Snapshot {
        revision: u64,
        token: Option<Token>,
        pose: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_pose: Option<WorkPose>,
        mode: Presence,
        recovery_blocked: bool,
    },
    /// No body token is included, even when clearance is still pending.
    OwnerDiagnostics {
        revision: u64,
        wait: Option<OwnerWaitReason>,
        can_locate: bool,
    },
    OwnerLocationResult {
        revision: u64,
        location: Option<OwnerLocation>,
    },
    Appearance {
        skin: String,
        motion: String,
    },
    Ack,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
impl Rect {
    pub fn valid(self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|v| v.is_finite() && v.abs() < 1e7)
            && self.width > 0.0
            && self.height > 0.0
    }
    pub fn contains(self, r: Self) -> bool {
        r.x >= self.x
            && r.y >= self.y
            && r.x + r.width <= self.x + self.width
            && r.y + r.height <= self.y + self.height
    }
    pub fn overlaps(self, r: Self) -> bool {
        self.x < r.x + r.width
            && r.x < self.x + self.width
            && self.y < r.y + r.height
            && r.y < self.y + self.height
    }
}
pub fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}
pub fn valid_wayland_owner_challenge(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
pub fn valid_token(token: &Token) -> bool {
    identifier(&token.companion_id)
        && identifier(&token.host_id)
        && identifier(&token.boot_id)
        && identifier(&token.surface_id)
        && token.incarnation > 0
        && token.epoch > 0
}
pub fn decode(bytes: &[u8]) -> Result<Envelope, String> {
    if bytes.len() > MAX_FRAME {
        return Err("frame_limit".into());
    }
    let value: serde_json::Value = strict_json::parse(bytes).map_err(|_| "invalid_json")?;
    if let Some(body) = value.get("body").and_then(|v| v.as_object()) {
        if matches!(
            body.get("type").and_then(|v| v.as_str()),
            Some(
                "recall"
                    | "resync"
                    | "eva_hello"
                    | "operator_hello"
                    | "desktop_hello"
                    | "withdraw"
                    | "resume"
            )
        ) && body.len() != 1
        {
            return Err("unknown_fields".into());
        }
    }
    // Deserialize directly to structs: serde rejects duplicate and unknown fields, unlike Value roundtrips.
    let e: Envelope = serde_json::from_slice(bytes).map_err(|_| "invalid_schema")?;
    if e.protocol_version != VERSION {
        return Err("protocol_version".into());
    }
    if !identifier(&e.event_id)
        || !identifier(&e.source_id)
        || !identifier(&e.session_id)
        || e.source_seq == 0
    {
        return Err("invalid_envelope".into());
    }
    match &e.body {
        Request::WithdrawIntent {
            intent,
            previous_token,
            ..
        } if *intent == 0
            || *intent >= u64::MAX - 1024
            || previous_token.as_ref().is_some_and(|t| !valid_token(t)) =>
        {
            return Err("invalid_withdrawal_intent".into())
        }
        Request::ResumeWithdrawal { intent, .. } if *intent == 0 || *intent >= u64::MAX - 1024 => {
            return Err("invalid_withdrawal_intent".into())
        }
        Request::ActivateHost { connection_nonce }
        | Request::WithdrawIntent {
            connection_nonce, ..
        }
        | Request::ResumeWithdrawal {
            connection_nonce, ..
        }
        | Request::HostMetadata {
            connection_nonce, ..
        } if !identifier(connection_nonce) => return Err("invalid_connection_nonce".into()),
        Request::HostMetadata {
            admission_epoch,
            metadata,
            ..
        } if *admission_epoch == 0
            || match metadata {
                HostMetadata::Geometry {
                    viewport,
                    candidates,
                    exclusions,
                    ..
                } => {
                    !viewport.valid()
                        || candidates.len() > MAX_REGIONS
                        || exclusions.len() > MAX_REGIONS
                        || candidates.iter().chain(exclusions).any(|r| !r.valid())
                }
                HostMetadata::ContextObserved { context } => !valid_context(context),
                _ => false,
            } =>
        {
            return Err("invalid_host_metadata".into())
        }
        Request::HelloWithFeatures { features, .. } if !valid_host_features(features) => {
            return Err("invalid_host_features".into())
        }
        Request::X11LossClaim { window_xid } if *window_xid == 0 => {
            return Err("invalid_x11_loss_claim".into())
        }
        Request::X11LossObserver {
            observer_generation,
        } if !identifier(observer_generation) => return Err("invalid_x11_loss_observer".into()),
        Request::X11LossEnrollment { challenge, binding }
            if !identifier(challenge)
                || binding.as_ref().is_some_and(|binding| !binding.valid()) =>
        {
            return Err("invalid_x11_loss_enrollment".into())
        }
        Request::X11LossConfirmation { receipt } if !receipt.valid() => {
            return Err("invalid_x11_loss_confirmation".into())
        }
        Request::LocatePreviousOwner { revision } if *revision == 0 => {
            return Err("invalid_owner_diagnostics_revision".into())
        }
        Request::X11PreviousOwnerLocated {
            request_id,
            binding_id,
            location,
        } if !identifier(request_id)
            || !identifier(binding_id)
            || location.as_ref().is_some_and(|location| !location.valid()) =>
        {
            return Err("invalid_owner_location".into())
        }
        Request::WaylandOwnerBound { challenge } if !valid_wayland_owner_challenge(challenge) => {
            return Err("invalid_wayland_owner_challenge".into())
        }
        Request::WaylandPreviousOwnerLocated {
            request_id,
            binding_id,
            location,
        } if !valid_wayland_owner_challenge(request_id)
            || !valid_wayland_owner_challenge(binding_id)
            || location.as_ref().is_some_and(|location| !location.valid()) =>
        {
            return Err("invalid_owner_location".into())
        }
        Request::DialogueHistory {
            request_id,
            context,
            before,
            ..
        } if *request_id == 0
            || !valid_context(context)
            || before.as_ref().is_some_and(|c| !history::cursor_valid(c)) =>
        {
            return Err("invalid_history_request".into())
        }
        Request::VoiceTextReview {
            request_id,
            context,
            scope,
        } if *request_id == 0 || !valid_context(context) || !valid_scope(scope) => {
            return Err("invalid_voice_text_request".into())
        }
        Request::VoiceTextForget {
            request_id,
            context,
        } if *request_id == 0 || !valid_context(context) => {
            return Err("invalid_voice_text_request".into())
        }
        Request::CognitionNoticeDisplayed { notice_id }
        | Request::CognitionNoticeDismissed { notice_id }
            if !identifier(notice_id) =>
        {
            return Err("invalid_notice".into())
        }
        Request::CognitionProposalApprove {
            proposal_id,
            context,
            digest,
        } if !identifier(proposal_id) || !valid_context(context) || !digest_hex(digest) => {
            return Err("invalid_proposal".into())
        }
        Request::CognitionProposalDecline { proposal_id } if !identifier(proposal_id) => {
            return Err("invalid_proposal".into())
        }
        Request::PlanCreate { context, plan_json }
            if !valid_context(context) || plan_json.len() > 16 * 1024 =>
        {
            return Err("invalid_plan_request".into());
        }
        Request::PlanCatalog { context } if !valid_context(context) => {
            return Err("invalid_plan_catalog".into());
        }
        Request::PlanRead { context, plan_id } | Request::PlanReview { context, plan_id }
            if !valid_context(context) || !identifier(plan_id) =>
        {
            return Err("invalid_plan_request".into());
        }
        Request::PlanProofRead {
            context,
            plan_id,
            digest,
            offset,
        } if !valid_context(context)
            || !identifier(plan_id)
            || !digest_hex(digest)
            || *offset >= 32 =>
        {
            return Err("invalid_plan_proof_request".into());
        }
        Request::PlanRepairProofRead {
            context,
            plan_id,
            digest,
            offset,
            repair_snapshot,
        } if !valid_context(context)
            || !identifier(plan_id)
            || !digest_hex(digest)
            || !matches!(*offset, 0 | 8 | 16 | 24)
            || match repair_snapshot {
                None => *offset != 0,
                Some(snapshot) => *offset == 0 || !digest_hex(snapshot),
            } =>
        {
            return Err("invalid_plan_repair_proof_request".into());
        }
        Request::PlanReportSeal {
            context,
            plan_id,
            evidence_digest,
        } if !valid_context(context) || !identifier(plan_id) || !digest_hex(evidence_digest) => {
            return Err("invalid_plan_report_seal".into());
        }
        Request::PlanReportRead {
            context,
            plan_id,
            offset,
            report_digest,
        } if !valid_context(context)
            || !identifier(plan_id)
            || *offset >= 512 * 1024
            || report_digest
                .as_ref()
                .is_some_and(|digest| !digest_hex(digest))
            || (*offset != 0 && report_digest.is_none()) =>
        {
            return Err("invalid_plan_report_read".into());
        }
        Request::PlanReportCatalog {
            context,
            offset,
            catalog_digest,
        } if !valid_context(context)
            || *offset as usize >= MAX_RETAINED_PLAN_REPORTS
            || !(*offset as usize).is_multiple_of(RETAINED_PLAN_REPORTS_PAGE_SIZE)
            || (*offset == 0 && catalog_digest.is_some())
            || (*offset != 0 && catalog_digest.is_none())
            || catalog_digest
                .as_ref()
                .is_some_and(|digest| !digest_hex(digest)) =>
        {
            return Err("invalid_plan_report_catalog".into());
        }
        Request::PlanReportReleasePreview { context, plan_id }
            if !valid_context(context) || !identifier(plan_id) =>
        {
            return Err("invalid_plan_report_release_preview".into());
        }
        Request::PlanReportProcedureReview {
            context,
            plan_id,
            report_digest,
        } if !valid_context(context)
            || context.project_id.is_none()
            || !identifier(plan_id)
            || !digest_hex(report_digest) =>
        {
            return Err("invalid_plan_report_procedure_review".into());
        }
        Request::PlanReportRelease {
            context,
            plan_id,
            release_digest,
        } if !valid_context(context) || !identifier(plan_id) || !digest_hex(release_digest) => {
            return Err("invalid_plan_report_release".into());
        }
        Request::PlanReportRetentionPreview { context, plan_id }
            if !valid_context(context) || !identifier(plan_id) =>
        {
            return Err("invalid_plan_report_retention_preview".into());
        }
        Request::PlanRetireRetainingReport {
            context,
            plan_id,
            retention_digest,
        } if !valid_context(context) || !identifier(plan_id) || !digest_hex(retention_digest) => {
            return Err("invalid_plan_report_retention".into());
        }
        Request::PlanRetire {
            context,
            plan_id,
            digest,
        } if !valid_context(context) || !identifier(plan_id) || !digest_hex(digest) => {
            return Err("invalid_plan_retirement".into());
        }
        Request::PlanPrepareNode {
            request_id,
            context,
            plan_id,
            node_id,
            evidence_digest,
        } if !identifier(request_id)
            || !valid_context(context)
            || !identifier(plan_id)
            || node_id.trim().is_empty()
            || node_id.len() > 192
            || node_id.chars().any(char::is_control)
            || !digest_hex(evidence_digest) =>
        {
            return Err("invalid_plan_node_preparation".into());
        }
        Request::PlanRepairPropose {
            context,
            plan_id,
            node_id,
            evidence_digest,
        } if !valid_context(context)
            || !identifier(plan_id)
            || !digest_hex(evidence_digest)
            || node_id.trim().is_empty()
            || node_id.len() > 192
            || node_id.chars().any(char::is_control) =>
        {
            return Err("invalid_plan_repair_request".into());
        }
        Request::PlanRepairProposeReviewed {
            context,
            plan_id,
            node_id,
            evidence_digest,
            repair_digest,
        } if !valid_context(context)
            || !identifier(plan_id)
            || !digest_hex(evidence_digest)
            || !digest_hex(repair_digest)
            || node_id.trim().is_empty()
            || node_id.len() > 192
            || node_id.chars().any(char::is_control) =>
        {
            return Err("invalid_plan_repair_request".into());
        }
        Request::PlanSelect {
            context,
            plan_id,
            node_id,
            proposal_id,
            digest,
        }
        | Request::PlanSelectReviewed {
            context,
            plan_id,
            node_id,
            proposal_id,
            proposal_digest: digest,
            ..
        } if !identifier(proposal_id)
            || !digest_hex(digest)
            || !valid_context(context)
            || !identifier(plan_id)
            || node_id.trim().is_empty()
            || node_id.len() > 192
            || node_id.chars().any(char::is_control) =>
        {
            return Err("invalid_plan_request".into());
        }
        Request::PlanReportRecoveryExport {
            request_id,
            context,
            plan_id,
            report_digest,
            catalog_digest,
        }
        | Request::PlanReportRecoveryCancel {
            request_id,
            context,
            plan_id,
            report_digest,
            catalog_digest,
        } if !identifier(request_id)
            || !valid_context(context)
            || !identifier(plan_id)
            || !digest_hex(report_digest)
            || !digest_hex(catalog_digest) =>
        {
            return Err("invalid_plan_report_recovery".into());
        }
        Request::PlanReportRecoveryClaim {
            request_id,
            context,
            code,
        } if !identifier(request_id) || !valid_context(context) || !valid_transfer_code(code) => {
            return Err("invalid_plan_report_recovery".into());
        }
        Request::PlanRecoveryExport {
            request_id,
            context,
            plan_id,
            evidence_digest,
        }
        | Request::PlanRecoveryCancel {
            request_id,
            context,
            plan_id,
            evidence_digest,
        } if !identifier(request_id)
            || !valid_context(context)
            || !identifier(plan_id)
            || !digest_hex(evidence_digest) =>
        {
            return Err("invalid_plan_recovery".into());
        }
        Request::PlanRecoveryClaim {
            request_id,
            context,
            code,
        } if !identifier(request_id) || !valid_context(context) || !valid_transfer_code(code) => {
            return Err("invalid_plan_recovery".into());
        }
        Request::PlanTransferExport {
            context,
            plan_id,
            evidence_digest,
            receiver,
        } if !valid_context(context)
            || !valid_context(receiver)
            || !identifier(plan_id)
            || !digest_hex(evidence_digest) =>
        {
            return Err("invalid_plan_transfer".into());
        }
        Request::PlanTransferClaim { context, code }
            if !valid_context(context) || !valid_transfer_code(code) =>
        {
            return Err("invalid_plan_transfer".into());
        }
        Request::PlanSelectReviewed {
            request_id,
            evidence_digest,
            ..
        } if !identifier(request_id) || !digest_hex(evidence_digest) => {
            return Err("invalid_plan_selection_review".into());
        }
        Request::PlanApproveSelected {
            context,
            selection_id,
        } if !valid_context(context) || !identifier(selection_id) => {
            return Err("invalid_plan_approval".into());
        }
        Request::WatchTask { context } | Request::GoalList { context }
            if !valid_context(context) =>
        {
            return Err("invalid_goal_request".into())
        }
        Request::GoalCancel { goal_id } if !identifier(goal_id) => {
            return Err("invalid_goal_request".into())
        }
        Request::AgentHandoffReceipt {
            operation_id,
            outcome,
        } if !identifier(operation_id)
            || match outcome {
                HandoffOutcome::TaskCreated { agent_task_id } => !identifier(agent_task_id),
                HandoffOutcome::Unavailable { reason } => !identifier(reason),
                _ => false,
            } =>
        {
            return Err("invalid_handoff_receipt".into())
        }
        Request::AgentTaskStatus {
            operation_id,
            agent_task_id,
            ..
        } if !identifier(operation_id) || !identifier(agent_task_id) => {
            return Err("invalid_handoff_receipt".into())
        }
        Request::AgentTaskProgress {
            operation_id,
            agent_task_id,
            runtime_id,
            epoch,
            ..
        } if !identifier(operation_id)
            || !identifier(agent_task_id)
            || runtime_id.len() != 36
            || !runtime_id.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
            || *epoch == 0 =>
        {
            return Err("invalid_task_progress".into())
        }
        Request::MemoryScopes { after: Some(after) }
            if !(after == "global"
                || after
                    .strip_prefix("project:")
                    .or_else(|| after.strip_prefix("task:"))
                    .is_some_and(identifier)) =>
        {
            return Err("invalid_memory_scope_cursor".into())
        }
        Request::TaskScopes { after: Some(after) } if !identifier(after) => {
            return Err("invalid_scope_cursor".into())
        }
        Request::TaskSharePropose {
            task_id,
            target_host_id,
        } if !identifier(task_id) || !identifier(target_host_id) => {
            return Err("invalid_task_share".into())
        }
        Request::TaskShareApprove { review_id, digest }
        | Request::MemoryScopeApprove {
            review_id, digest, ..
        } if !identifier(review_id)
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            return Err("invalid_scope_review".into())
        }
        Request::MemoryScopeReviewRequested { context, scope }
            if !valid_context(context) || !valid_scope(scope) =>
        {
            return Err("invalid_memory_management_scope".into())
        }
        Request::ProfileName { name }
            if name.trim().is_empty() || name.len() > 64 || name.chars().any(char::is_control) =>
        {
            return Err("invalid_profile_name".into())
        }
        Request::VoiceAcquire { session_id }
        | Request::VoiceRelease { session_id }
        | Request::VoiceContext { session_id, .. }
            if !identifier(session_id) =>
        {
            return Err("invalid_voice_session".into())
        }
        Request::ContextObserved { context }
        | Request::ProactivityControl { context, .. }
        | Request::MemoryUse { context, .. }
        | Request::ContextAccessGranted { context, .. }
            if !valid_context(context) =>
        {
            return Err("invalid_context".into())
        }
        Request::MemoryUse { scopes, .. }
            if scopes.len() > 3 || scopes.iter().any(|s| !valid_scope(s)) =>
        {
            return Err("invalid_memory_scopes".into())
        }
        Request::WorkspaceContextBegin {
            context,
            packet_id,
            conversation,
            revision,
            bytes,
            digest,
        } if !valid_context(context)
            || context.project_id.is_none()
            || !identifier(packet_id)
            || !workspace_conversation_id(conversation)
            || *revision == 0
            || *bytes == 0
            || *bytes > MAX_WORKSPACE_UPLOAD
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            return Err("invalid_workspace_context_upload".into());
        }
        Request::WorkspaceContextChunk {
            context,
            packet_id,
            text,
            index,
        } if !valid_context(context)
            || !identifier(packet_id)
            || text.is_empty()
            || text.len() > MAX_WORKSPACE_CHUNK
            || *index >= MAX_WORKSPACE_UPLOAD as u32 =>
        {
            return Err("invalid_workspace_context_chunk".into());
        }
        Request::WorkspaceContextReview { context, packet_id }
        | Request::WorkspaceContextCancel { context, packet_id }
            if !valid_context(context) || !identifier(packet_id) =>
        {
            return Err("invalid_workspace_context_review".into());
        }
        Request::DialogueStartWorkspace {
            turn_id,
            context,
            text,
            packet_id,
            review_id,
            digest,
        } if !valid_context(context)
            || !identifier(turn_id)
            || text.trim().is_empty()
            || text.len() > 8192
            || !identifier(packet_id)
            || !identifier(review_id)
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            return Err("invalid_workspace_context_submit".into());
        }
        Request::ContextAccessRequested {
            context,
            text,
            source_event_id,
            ..
        } if !valid_context(context)
            || text.is_empty()
            || text.len() > 4096
            || !identifier(source_event_id) =>
        {
            return Err("invalid_context_selection".into())
        }
        Request::MemoryList {
            context,
            scope,
            query,
            before_id,
        } if !valid_context(context)
            || !valid_scope(scope)
            || query.len() > 256
            || before_id.is_some_and(|i| i <= 0) =>
        {
            return Err("invalid_memory_query".into())
        }
        Request::MemoryProposeTyped { change, .. }
            if !matches!(change, MemoryChange::Put { .. }) =>
        {
            return Err("typed_memory_requires_put".into());
        }
        Request::MemoryPropose { context, change }
        | Request::MemoryProposeTyped {
            context, change, ..
        } if !valid_context(context)
            || match change {
                MemoryChange::Put {
                    scope,
                    key,
                    value,
                    source_event_id,
                    ..
                } => {
                    !valid_scope(scope)
                        || !identifier(key)
                        || !identifier(source_event_id)
                        || value.is_empty()
                        || value.len() > 8192
                }
                MemoryChange::Delete {
                    id,
                    expected_revision,
                } => *id <= 0 || *expected_revision == 0,
                MemoryChange::SetConfidence {
                    id,
                    expected_revision,
                    confidence_permille,
                    half_life_ms,
                } => {
                    *id <= 0
                        || *expected_revision == 0
                        || confidence_permille.is_some_and(|value| value > 1000)
                        || half_life_ms.is_some_and(|value| value == 0 || value > i64::MAX as u64)
                        || (half_life_ms.is_some() && confidence_permille.is_none())
                }
                MemoryChange::Clear { scope } => !valid_scope(scope),
            } =>
        {
            return Err("invalid_memory_change".into())
        }
        Request::MemoryApprove {
            context,
            review_id,
            digest,
        } if !valid_context(context)
            || *review_id == 0
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            return Err("invalid_memory_review".into())
        }
        Request::DialogueStart {
            turn_id,
            context,
            text,
            approved_selection,
        }
        | Request::DialogueStartRouted {
            turn_id,
            context,
            text,
            approved_selection,
            ..
        } if !identifier(turn_id)
            || !valid_context(context)
            || text.is_empty()
            || text.len() > 8192
            || approved_selection.as_ref().is_some_and(|s| {
                s.context != *context
                    || s.text.len() > 4096
                    || !identifier(&s.consent_id)
                    || !identifier(&s.source_event_id)
            }) =>
        {
            return Err("invalid_dialogue_context_or_limits".into())
        }
        Request::ConversationControl { context, .. } if !valid_context(context) => {
            return Err("invalid_conversation_context".into())
        }
        Request::ConversationSelectionGrant {
            context,
            consent_id,
        } if !valid_context(context) || !identifier(consent_id) => {
            return Err("invalid_conversation_grant".into())
        }
        Request::ConversationTransferExport { context }
        | Request::ConversationTransferRevoke { context }
            if !valid_context(context) =>
        {
            return Err("invalid_conversation_transfer".into())
        }
        Request::ConversationTransferImport { context, code }
            if !valid_context(context) || !valid_conversation_transfer_code(code) =>
        {
            return Err("invalid_conversation_transfer".into())
        }
        Request::DialogueCancel { turn_id } | Request::DialogueDisplayed { turn_id }
            if !identifier(turn_id) =>
        {
            return Err("invalid_turn".into())
        }
        Request::Hello { host }
        | Request::CompositorHello { host }
        | Request::HelloWithFeatures { host, .. }
            if host.id != e.source_id
                || !identifier(&host.id)
                || !identifier(&host.surface_id)
                || host.incarnation == 0 =>
        {
            return Err("invalid_host".into())
        }
        Request::Appearance { skin, motion }
            if ![
                "cat", "fox", "robot", "ghost", "cursor", "beetle", "night", "stardust",
            ]
            .contains(&skin.as_str())
                || !["full", "calm", "static"].contains(&motion.as_str()) =>
        {
            return Err("invalid_appearance".into())
        }
        Request::TaskObservation { task_id, .. } if !identifier(task_id) => {
            return Err("invalid_task".into())
        }
        Request::Audio {
            turn_id,
            generated_samples,
            played_samples,
            ..
        } if !identifier(turn_id) || played_samples.is_some_and(|p| p > *generated_samples) => {
            return Err("invalid_audio".into())
        }
        Request::Geometry {
            viewport,
            candidates,
            exclusions,
            ..
        } if !viewport.valid()
            || candidates.len() > MAX_REGIONS
            || exclusions.len() > MAX_REGIONS
            || candidates.iter().chain(exclusions).any(|r| !r.valid()) =>
        {
            return Err("invalid_geometry".into())
        }
        _ => {}
    }
    Ok(e)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_report_requests_require_exact_digest_and_consistent_byte_cursor() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"report","source_id":"operator","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        let seal = serde_json::json!({"type":"plan_report_seal","context":context,"plan_id":"plan-1","evidence_digest":"a".repeat(64)});
        assert!(matches!(
            decode(&wire(seal.clone())).unwrap().body,
            Request::PlanReportSeal { .. }
        ));
        let read = serde_json::json!({"type":"plan_report_read","context":context,"plan_id":"plan-1","offset":0,"report_digest":null});
        assert!(matches!(
            decode(&wire(read.clone())).unwrap().body,
            Request::PlanReportRead { .. }
        ));
        for (field, value) in [
            ("offset", serde_json::json!(1)),
            ("offset", serde_json::json!(512 * 1024)),
            ("report_digest", serde_json::json!("z".repeat(64))),
            ("plan_id", serde_json::json!("bad id")),
        ] {
            let mut invalid = read.clone();
            invalid[field] = value;
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut next = read.clone();
        next["offset"] = serde_json::json!(1);
        next["report_digest"] = serde_json::json!("b".repeat(64));
        assert!(decode(&wire(next)).is_ok());
        let mut invalid = seal.clone();
        invalid["evidence_digest"] = serde_json::json!("a".repeat(63));
        assert!(decode(&wire(invalid)).is_err());
        let mut invalid = seal;
        invalid["context"]["host_id"] = serde_json::json!("bad host");
        assert!(decode(&wire(invalid)).is_err());
    }

    #[test]
    fn report_recovery_requests_require_exact_report_catalog_and_request_identity() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"report-recovery","source_id":"host","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        for kind in ["plan_report_recovery_export", "plan_report_recovery_cancel"] {
            let request = serde_json::json!({"type":kind,"request_id":"request-1","context":context,
                "plan_id":"plan-1","report_digest":"a".repeat(64),"catalog_digest":"b".repeat(64)});
            assert!(decode(&wire(request.clone())).is_ok());
            for field in ["report_digest", "catalog_digest"] {
                let mut invalid = request.clone();
                invalid[field] = serde_json::json!("A".repeat(64));
                assert!(decode(&wire(invalid)).is_err());
            }
            let mut invalid = request;
            invalid["request_id"] = serde_json::json!("bad request");
            assert!(decode(&wire(invalid)).is_err());
        }
        let claim = serde_json::json!({"type":"plan_report_recovery_claim","request_id":"request-1","context":context,"code":"a".repeat(32)});
        assert!(decode(&wire(claim.clone())).is_ok());
        for code in ["", "a", &"A".repeat(32), &"a".repeat(33)] {
            let mut invalid = claim.clone();
            invalid["code"] = serde_json::json!(code);
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut invalid = claim;
        invalid["context"]["host_id"] = serde_json::json!("bad host");
        assert!(decode(&wire(invalid)).is_err());
    }

    #[test]
    fn plan_recovery_requests_bind_scope_evidence_and_canonical_code() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"recovery","source_id":"host","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        for kind in ["plan_recovery_export", "plan_recovery_cancel"] {
            let request = serde_json::json!({"type":kind,"request_id":"recovery-request","context":context,"plan_id":"plan-1","evidence_digest":"a".repeat(64)});
            assert!(decode(&wire(request.clone())).is_ok());
            let mut invalid_id = request.clone();
            invalid_id["request_id"] = serde_json::json!("bad request");
            assert!(decode(&wire(invalid_id)).is_err());
            for digest in ["", "a", &"A".repeat(64)] {
                let mut invalid = request.clone();
                invalid["evidence_digest"] = serde_json::json!(digest);
                assert!(decode(&wire(invalid)).is_err());
            }
            let mut invalid = request;
            invalid["context"]["pane_id"] = serde_json::json!("bad pane");
            assert!(decode(&wire(invalid)).is_err());
        }
        let claim = serde_json::json!({"type":"plan_recovery_claim","request_id":"recovery-request","context":context,"code":"a".repeat(32)});
        assert!(matches!(
            decode(&wire(claim.clone())).unwrap().body,
            Request::PlanRecoveryClaim { .. }
        ));
        let mut invalid_request = claim.clone();
        invalid_request["request_id"] = serde_json::json!("bad request");
        assert!(decode(&wire(invalid_request)).is_err());
        for code in ["", "a", &"A".repeat(32), &"a".repeat(33)] {
            let mut invalid = claim.clone();
            invalid["code"] = serde_json::json!(code);
            assert!(decode(&wire(invalid)).is_err());
        }
        assert_eq!(
            serde_json::to_value(PlanRecoveryAction::Export).unwrap(),
            "export"
        );
        assert_eq!(
            serde_json::to_value(PlanRecoveryAction::Cancel).unwrap(),
            "cancel"
        );
        assert_eq!(
            serde_json::to_value(PlanRecoveryAction::Claim).unwrap(),
            "claim"
        );
    }

    #[test]
    fn report_release_requests_require_explicit_plan_scope_and_canonical_approval() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"release","source_id":"operator","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        let preview = serde_json::json!({"type":"plan_report_release_preview","plan_id":"plan-1","context":context});
        assert!(matches!(
            decode(&wire(preview)).unwrap().body,
            Request::PlanReportReleasePreview { .. }
        ));
        let request = serde_json::json!({"type":"plan_report_release","plan_id":"plan-1","context":context,"release_digest":"a".repeat(64)});
        assert!(matches!(
            decode(&wire(request.clone())).unwrap().body,
            Request::PlanReportRelease { .. }
        ));
        for invalid_digest in ["", "a", &"A".repeat(64), &"a".repeat(65)] {
            let mut invalid = request.clone();
            invalid["release_digest"] = serde_json::json!(invalid_digest);
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut invalid = request;
        invalid["context"]["pane_id"] = serde_json::json!("bad pane");
        assert!(decode(&wire(invalid)).is_err());
    }

    #[test]
    fn report_retention_wire_is_explicit_and_requires_canonical_scope_and_digest() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"retain","source_id":"operator","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        let preview = serde_json::json!({"type":"plan_report_retention_preview","plan_id":"plan-1","context":context});
        assert!(matches!(
            decode(&wire(preview.clone())).unwrap().body,
            Request::PlanReportRetentionPreview { .. }
        ));
        let confirm = serde_json::json!({"type":"plan_retire_retaining_report","plan_id":"plan-1","context":context,"retention_digest":"a".repeat(64)});
        assert!(matches!(
            decode(&wire(confirm.clone())).unwrap().body,
            Request::PlanRetireRetainingReport { .. }
        ));
        for bad in ["", "abc", &"A".repeat(64), &"a".repeat(65)] {
            let mut value = confirm.clone();
            value["retention_digest"] = serde_json::json!(bad);
            assert!(decode(&wire(value)).is_err());
        }
        for mut value in [preview, confirm] {
            value["context"]["pane_id"] = serde_json::json!("bad pane");
            assert!(decode(&wire(value)).is_err());
        }
        let mut missing = serde_json::to_value(Request::PlanRetireRetainingReport {
            plan_id: "plan-1".into(),
            context: serde_json::from_value(context).unwrap(),
            retention_digest: "a".repeat(64),
        })
        .unwrap();
        missing.as_object_mut().unwrap().remove("retention_digest");
        assert!(decode(&wire(missing)).is_err());
    }

    #[test]
    fn retained_report_reads_validate_identity_digest_and_byte_cursor() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"report","source_id":"host","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        let read = serde_json::json!({"type":"plan_report_read","context":context,"plan_id":"plan-1","offset":0,"report_digest":"a".repeat(64)});
        assert!(matches!(
            decode(&wire(read.clone())).unwrap().body,
            Request::PlanReportRead { .. }
        ));
        for (field, value) in [
            ("offset", serde_json::json!(512 * 1024)),
            ("report_digest", serde_json::json!("z".repeat(64))),
            ("plan_id", serde_json::json!("bad id")),
        ] {
            let mut invalid = read.clone();
            invalid[field] = value;
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut next = read.clone();
        next["offset"] = serde_json::json!(1);
        assert!(decode(&wire(next.clone())).is_ok());
        next["report_digest"] = serde_json::Value::Null;
        assert!(decode(&wire(next)).is_err());
        let mut invalid = read;
        invalid["context"]["host_id"] = serde_json::json!("bad host");
        assert!(decode(&wire(invalid)).is_err());
    }

    #[test]
    fn retained_report_catalog_requests_require_bounded_digest_pagination() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1,"event_id":"catalog","source_id":"operator","source_seq":1,
                "boot_id":"boot","session_id":"session","body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7});
        let first = serde_json::json!({"type":"plan_report_catalog","context":context,"offset":0,"catalog_digest":null});
        let next = serde_json::json!({"type":"plan_report_catalog","context":context,"offset":8,"catalog_digest":"a".repeat(64)});
        assert!(matches!(
            decode(&wire(first.clone())).unwrap().body,
            Request::PlanReportCatalog { offset: 0, .. }
        ));
        assert!(matches!(
            decode(&wire(next.clone())).unwrap().body,
            Request::PlanReportCatalog { offset: 8, .. }
        ));
        for offset in [1, 7, 9, 128, u32::MAX] {
            let mut invalid = next.clone();
            invalid["offset"] = serde_json::json!(offset);
            assert!(decode(&wire(invalid)).is_err());
        }
        for digest in [
            serde_json::Value::Null,
            serde_json::json!("A".repeat(64)),
            serde_json::json!("a".repeat(63)),
        ] {
            let mut invalid = next.clone();
            invalid["catalog_digest"] = digest;
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut invalid = first;
        invalid["catalog_digest"] = serde_json::json!("a".repeat(64));
        assert!(decode(&wire(invalid)).is_err());
        let mut invalid = next;
        invalid["context"]["pane_id"] = serde_json::json!("bad pane");
        assert!(decode(&wire(invalid)).is_err());
    }

    #[test]
    fn half_life_is_optional_reviewed_data_with_signed_storage_bounds() {
        let plain = MemoryChange::SetConfidence {
            id: 1,
            expected_revision: 1,
            confidence_permille: Some(750),
            half_life_ms: None,
        };
        assert!(serde_json::to_value(plain)
            .unwrap()
            .get("half_life_ms")
            .is_none());
        for (score, half_life, valid) in [
            (serde_json::json!(900), serde_json::json!(0), false),
            (serde_json::json!(900), serde_json::json!(1), true),
            (serde_json::json!(900), serde_json::json!(i64::MAX), true),
            (
                serde_json::json!(900),
                serde_json::json!(i64::MAX as u64 + 1),
                false,
            ),
            (serde_json::Value::Null, serde_json::json!(100), false),
        ] {
            let wire =
                serde_json::to_vec(&serde_json::json!({"protocol_version":1,"event_id":"decay",
                "source_id":"host","source_seq":1,"boot_id":"boot","session_id":"session",
                "body":{"type":"memory_propose","context":{"host_id":"host","pane_id":"pane",
                    "task_id":null,"project_id":null,"revision":1},
                    "change":{"operation":"set_confidence","id":1,"expected_revision":1,
                        "confidence_permille":score,"half_life_ms":half_life}}}))
                .unwrap();
            assert_eq!(decode(&wire).is_ok(), valid);
        }
    }

    #[test]
    fn confidence_uses_existing_review_and_explicit_metadata_negotiation() {
        let mut features = vec![
            HostFeature::WithdrawalResumeV1,
            HostFeature::DialogueHistoryV1,
            HostFeature::VoiceTextV1,
            HostFeature::CognitionNoticeV1,
            HostFeature::CognitionProposalV1,
        ];
        features.push(HostFeature::MemoryConfidenceV1);
        assert!(!valid_host_features(&features));
        features.insert(5, HostFeature::MemoryManagementMetadataV1);
        assert!(valid_host_features(&features));
        features.push(HostFeature::MemoryConfidenceV1);
        assert!(!valid_host_features(&features));
        for score in [
            serde_json::Value::Null,
            serde_json::json!(0),
            serde_json::json!(1000),
            serde_json::json!(1001),
        ] {
            let wire = serde_json::to_vec(&serde_json::json!({"protocol_version":1,
            "event_id":"confidence", "source_id":"host", "source_seq":1,
            "boot_id":"boot", "session_id":"session", "body":{
                "type":"memory_propose", "context":{"host_id":"host","pane_id":"pane",
                    "task_id":null,"project_id":null,"revision":1},
                "change":{"operation":"set_confidence","id":1,"expected_revision":1,
                    "confidence_permille":score}
            }}))
            .unwrap();
            assert_eq!(decode(&wire).is_ok(), score != serde_json::json!(1001));
        }
        let mut metadata = MemoryManagementMetadata {
            kind: MemoryManagementKind::Note,
            origin: MemoryManagementOrigin::User,
            source_refs: vec![],
            updated_at: Some(10),
            confidence: None,
        };
        assert!(serde_json::to_value(&metadata)
            .unwrap()
            .get("confidence")
            .is_none());
        metadata.confidence = Some(MemoryConfidence {
            permille: 750,
            assessed_at: 20,
            half_life_ms: None,
            effective_permille: None,
        });
        assert_eq!(
            serde_json::to_value(&metadata).unwrap()["confidence"]["permille"],
            750
        );
    }

    #[test]
    fn typed_memory_feature_requires_ordered_management_metadata() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            MemoryTypedV1,
        ];
        assert!(!valid_host_features(&features));
        features.insert(5, MemoryManagementMetadataV1);
        assert!(valid_host_features(&features));
        features.push(WorkspaceContextV1);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn reviewed_plan_selection_requires_both_digests_and_a_separate_confirmation() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version": 1, "event_id": "selection", "source_id": "host",
                "source_seq": 1, "boot_id": "boot", "session_id": "session", "body": body,
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"host","pane_id":"pane","task_id":null,
            "project_id":"project","revision":7});
        let binding = serde_json::json!({"type":"plan_select_reviewed", "request_id":"review-1",
            "context":context, "plan_id":"plan-1", "node_id":"build", "proposal_id":"proposal-1",
            "proposal_digest":"a".repeat(64), "evidence_digest":"b".repeat(64)});
        assert!(matches!(
            decode(&wire(binding.clone())).unwrap().body,
            Request::PlanSelectReviewed { .. }
        ));
        for field in ["request_id", "proposal_digest", "evidence_digest"] {
            let mut invalid = binding.clone();
            invalid[field] = serde_json::json!("bad value");
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut confirm = serde_json::json!({"type":"plan_approve_selected", "context":context,
            "selection_id":"selection-1"});
        assert!(matches!(
            decode(&wire(confirm.clone())).unwrap().body,
            Request::PlanApproveSelected { .. }
        ));
        confirm["proposal_id"] = serde_json::json!("proposal-1");
        assert!(decode(&wire(confirm)).is_err());
    }

    #[test]
    fn procedural_memory_review_is_explicit_and_put_only() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version": 1, "event_id": "event", "source_id": "h", "source_seq": 1,
                "boot_id": "b", "session_id": "s", "body": body,
            }))
            .unwrap()
        };
        let context = serde_json::json!({"host_id":"h","pane_id":"p","task_id":null,
            "project_id":"a","revision":1});
        let mut request = serde_json::json!({"type":"memory_propose_typed", "context":context,
            "kind":"procedure", "change":{"operation":"put", "scope":{"kind":"project","id":"a"},
                "key":"build-method", "value":"Review the build report before packaging", "source_event_id":"user-review",
                "expected_revision":null,"expires_at":null}});
        assert!(matches!(
            decode(&wire(request.clone())).unwrap().body,
            Request::MemoryProposeTyped {
                kind: MemoryManagementKind::Procedure,
                ..
            }
        ));
        let mut legacy = request.clone();
        legacy["type"] = serde_json::json!("memory_propose");
        legacy.as_object_mut().unwrap().remove("kind");
        assert!(decode(&wire(legacy)).is_ok());
        request["change"] =
            serde_json::json!({"operation":"clear","scope":{"kind":"project","id":"a"}});
        assert_eq!(
            decode(&wire(request.clone())).unwrap_err(),
            "typed_memory_requires_put"
        );
        request["kind"] = serde_json::json!("unrecognized-kind");
        assert!(decode(&wire(request)).is_err());
    }

    #[test]
    fn reject_unknown_duplicate_and_oversize() {
        let s = r#"{"protocol_version":1,"event_id":"x","source_id":"h","source_seq":1,"boot_id":"b","session_id":"s","body":{"type":"recall"}}"#;
        assert!(decode(s.as_bytes()).is_ok());
        assert!(decode(
            s.replace("\"source_seq\":1", "\"source_seq\":1,\"source_seq\":2")
                .as_bytes()
        )
        .is_err());
        assert!(decode(
            s.replace("\"type\":\"recall\"", "\"type\":\"recall\",\"shell\":\"x\"")
                .as_bytes()
        )
        .is_err());
        assert!(decode(&vec![b' '; MAX_FRAME + 1]).is_err());
    }
}

#[cfg(test)]
mod host_feature_tests {
    use super::*;

    #[test]
    fn report_procedure_requires_retained_reports_and_an_exact_scoped_digest() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            RetainedPlanReportsV1,
            PlanReportProcedureV1,
        ];
        assert!(valid_host_features(&features));
        assert!(valid_host_features(&features[..7]));
        features.swap(6, 7);
        assert!(!valid_host_features(&features));
        features.pop();
        assert!(!valid_host_features(&features));

        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1, "event_id":"procedure", "source_id":"host", "source_seq":1,
                "boot_id":"boot", "session_id":"session", "body":body
            }))
            .unwrap()
        };
        let valid = serde_json::json!({
            "type":"plan_report_procedure_review",
            "context":{"host_id":"host","pane_id":"pane","task_id":null,
                "project_id":"project","revision":7},
            "plan_id":"plan", "report_digest":"c".repeat(64)
        });
        let request = decode(&wire(valid.clone())).unwrap().body;
        assert!(matches!(request, Request::PlanReportProcedureReview { .. }));
        assert_eq!(serde_json::to_value(request).unwrap(), valid);
        for (field, value) in [
            ("/context/project_id", serde_json::Value::Null),
            ("/plan_id", "plan/other".into()),
            ("/report_digest", "c".repeat(63).into()),
            ("/report_digest", "C".repeat(64).into()),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(field).unwrap() = value;
            assert_eq!(
                decode(&wire(invalid)).unwrap_err(),
                "invalid_plan_report_procedure_review"
            );
        }
    }

    #[test]
    fn transferred_history_requires_transfer_and_preserves_legacy_negotiation() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            ConversationContextV1,
            ConversationTransferV1,
        ];
        assert!(valid_host_features(&features));
        assert!(!features.contains(&TransferredDialogueHistoryV1));
        features.push(TransferredDialogueHistoryV1);
        assert!(valid_host_features(&features));
        assert_eq!(
            serde_json::to_string(&TransferredDialogueHistoryV1).unwrap(),
            "\"transferred_dialogue_history_v1\""
        );
        let mut reordered = features.clone();
        let last = reordered.len() - 1;
        reordered.swap(last - 1, last);
        assert!(!valid_host_features(&reordered));
        let mut duplicated = features.clone();
        duplicated.push(TransferredDialogueHistoryV1);
        assert!(!valid_host_features(&duplicated));
        features.retain(|feature| *feature != ConversationTransferV1);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn report_recovery_requires_retained_reads_and_can_skip_active_recovery() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            RetainedPlanReportsV1,
            PlanReportRecoveryV1,
        ];
        assert!(valid_host_features(&features));
        assert!(valid_host_features(&features[..features.len() - 1]));
        features.retain(|feature| *feature != RetainedPlanReportsV1);
        assert!(!valid_host_features(&features));
        features.insert(6, RetainedPlanReportsV1);
        features.swap(6, 7);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn plan_recovery_requires_delegation_and_preserves_feature_order() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            PlanRecoveryV1,
        ];
        assert!(valid_host_features(&features));
        assert!(valid_host_features(&features[..features.len() - 1]));
        features.retain(|feature| *feature != CognitionDelegationV1);
        assert!(!valid_host_features(&features));
        features.insert(5, CognitionDelegationV1);
        features.push(PlanRecoveryV1);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn report_release_requires_read_capability_and_can_skip_retention_capability() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            RetainedPlanReportsV1,
            PlanReportReleaseV1,
        ];
        assert!(valid_host_features(&features));
        assert!(valid_host_features(&features[..features.len() - 1]));
        features.retain(|feature| *feature != RetainedPlanReportsV1);
        assert!(!valid_host_features(&features));
        features.insert(6, RetainedPlanReportsV1);
        features.swap(6, 7);
        assert!(!valid_host_features(&features));
        assert_eq!(
            serde_json::to_value(PlanReportReleaseAction::Preview).unwrap(),
            "preview"
        );
        assert_eq!(
            serde_json::to_value(PlanReportReleaseAction::Release).unwrap(),
            "release"
        );
    }

    #[test]
    fn plan_report_retention_requires_read_negotiation_and_ordered_tail() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            RetainedPlanReportsV1,
            PlanReportRetentionV1,
        ];
        assert!(valid_host_features(&features));
        assert!(valid_host_features(&features[..features.len() - 1]));
        features.retain(|feature| *feature != RetainedPlanReportsV1);
        assert!(!valid_host_features(&features));
        features.insert(6, RetainedPlanReportsV1);
        features.retain(|feature| *feature != CognitionDelegationV1);
        assert!(!valid_host_features(&features));
        features.insert(5, CognitionDelegationV1);
        features.swap(6, 7);
        assert!(!valid_host_features(&features));
        assert_eq!(
            serde_json::to_value(PlanReportAction::PreviewRetention).unwrap(),
            "preview_retention"
        );
        assert_eq!(
            serde_json::to_value(PlanReportAction::RetireRetaining).unwrap(),
            "retire_retaining"
        );
    }

    #[test]
    fn retained_plan_report_reads_require_delegation_and_ordered_tail_negotiation() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            RetainedPlanReportsV1,
        ];
        assert!(valid_host_features(&features));
        let old = &features[..features.len() - 1];
        assert!(valid_host_features(old));
        features.retain(|feature| *feature != CognitionDelegationV1);
        assert!(!valid_host_features(&features));
        features.insert(5, CognitionDelegationV1);
        features.push(RetainedPlanReportsV1);
        assert!(!valid_host_features(&features));
        features.pop();
        features.swap(5, 6);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn compaction_requires_context_and_sources_in_negotiated_order() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            ConversationContextV1,
            ConversationCompactionV1,
        ];
        assert!(!valid_host_features(&features));
        features.insert(6, ConversationSourcesV1);
        assert!(valid_host_features(&features));
        features.swap(6, 7);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn plan_validation_notices_require_delegation_and_proactivity() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            ProactivityControlsV1,
            PlanValidationNoticesV1,
        ];
        assert!(valid_host_features(&features));
        features.retain(|f| *f != CognitionDelegationV1);
        assert!(!valid_host_features(&features));
        features.insert(5, CognitionDelegationV1);
        features.retain(|f| *f != ProactivityControlsV1);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn notice_feature_extends_the_ordered_chain_only() {
        use HostFeature::*;
        assert!(valid_host_features(&[
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1
        ]));
        for skipped in [
            vec![WithdrawalResumeV1, CognitionNoticeV1],
            vec![WithdrawalResumeV1, DialogueHistoryV1, CognitionNoticeV1],
            vec![
                WithdrawalResumeV1,
                DialogueHistoryV1,
                CognitionNoticeV1,
                VoiceTextV1,
            ],
        ] {
            assert!(!valid_host_features(&skipped), "{skipped:?}");
        }
        assert_eq!(
            serde_json::to_value(CognitionNoticeV1).unwrap(),
            "cognition_notice_v1"
        );
    }
    fn notice() -> Notice {
        Notice {
            notice_id: "n-1".into(),
            context: ContextRef {
                host_id: "h".into(),
                pane_id: "p".into(),
                task_id: Some("build".into()),
                project_id: Some("alpha".into()),
                revision: 2,
            },
            task_ref: "task:build".into(),
            mode: "report_status".into(),
            text: "build 失败了。\n第二行".into(),
            explanation: "收到失败回执。".into(),
            evidence_refs: vec!["evt:task:build:3:failed".into()],
            offer: Some("交给 Agent 检查".into()),
        }
    }
    #[test]
    fn terminal_host_notice_references_are_bounded_and_observation_only() {
        let mut terminal = notice();
        terminal.task_ref = "host:previous-terminal".into();
        terminal.offer = None;
        assert!(valid_notice(&terminal));
        for reference in [
            "host:".to_owned(),
            "host:foreign terminal".to_owned(),
            format!("host:{}", "h".repeat(129)),
        ] {
            terminal.task_ref = reference;
            assert!(!valid_notice(&terminal));
        }
        terminal.task_ref = "host:previous-terminal".into();
        terminal.offer = Some("Restart".into());
        assert!(!valid_notice(&terminal));
        terminal.offer = None;
        terminal.mode = "offer_help".into();
        assert!(!valid_notice(&terminal));
    }

    #[test]
    fn terminal_host_notice_feature_requires_proactivity_and_preserves_order() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            TerminalHostNoticesV1,
        ];
        assert!(!valid_host_features(&features));
        features.insert(5, ProactivityControlsV1);
        assert!(valid_host_features(&features));
        features.push(ProjectNoticesV1);
        assert!(!valid_host_features(&features));
    }

    #[test]
    fn project_notices_require_the_current_project_and_observation_only_mode() {
        let mut project = notice();
        project.task_ref = "project:alpha".into();
        project.offer = None;
        assert!(valid_notice(&project));
        project.task_ref = "project:foreign".into();
        assert!(!valid_notice(&project));
        project.task_ref = "project:alpha".into();
        project.mode = "offer_help".into();
        assert!(!valid_notice(&project));
        project.mode = "report_status".into();
        project.offer = Some("Run a command".into());
        assert!(!valid_notice(&project));
        project.offer = None;
        project.context.project_id = None;
        assert!(!valid_notice(&project));
    }

    #[test]
    fn notices_are_bounded_and_carry_no_control_bytes() {
        assert!(valid_notice(&notice()));
        let bad: Vec<fn(&mut Notice)> = vec![
            |n| n.notice_id = "n 1".into(),
            |n| n.task_ref = "build".into(),
            |n| n.task_ref = "task:a b".into(),
            |n| n.text = "  ".into(),
            |n| n.text = "x".repeat(MAX_NOTICE_TEXT + 1),
            |n| n.text = "ok\u{1b}[2J".into(),
            |n| n.explanation = "ok\u{9b}m".into(),
            |n| n.evidence_refs = vec!["evt bad".into()],
            |n| n.evidence_refs = vec!["e".into(); MAX_NOTICE_EVIDENCE + 1],
            |n| n.offer = Some("\t".into()),
            |n| n.context.host_id = "h h".into(),
        ];
        for mutate in bad {
            let mut n = notice();
            mutate(&mut n);
            assert!(!valid_notice(&n), "{n:?}");
        }
        let wire = serde_json::json!({"type":"cognition_notice","notice":notice()});
        let back: Reply = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(back, Reply::CognitionNotice { notice: notice() });
        let mut extra = wire;
        extra["notice"]["authorized"] = true.into();
        assert!(serde_json::from_value::<Reply>(extra).is_err());
    }
    fn proposal(change: ProposalChange) -> CognitionProposal {
        CognitionProposal {
            proposal_id: "prop-1".into(),
            digest: "a".repeat(64),
            context: notice().context,
            change,
            explanation: "你让我盯着这个构建。".into(),
        }
    }
    #[test]
    fn proposals_and_goals_are_bounded_and_strict() {
        let watch = ProposalChange::WatchTask {
            task_ref: "task:build".into(),
            notify_on: vec![TaskStatus::Failed, TaskStatus::Succeeded],
            expires_at_ms: 10,
        };
        let remember = ProposalChange::Remember {
            scope: MemoryScope::Global,
            key: "eva-pref-1".into(),
            value: "工作时少聊天，完成再说".into(),
            memory_kind: "preference".into(),
            supersedes: Some(4),
            source_refs: vec!["mem:1".into()],
        };
        assert!(valid_proposal(&proposal(watch.clone())));
        assert!(valid_proposal(&proposal(remember.clone())));
        let mut p = proposal(watch.clone());
        p.digest = "A".repeat(64);
        assert!(!valid_proposal(&p));
        let bad: Vec<ProposalChange> = vec![
            ProposalChange::WatchTask {
                task_ref: "build".into(),
                notify_on: vec![TaskStatus::Failed],
                expires_at_ms: 1,
            },
            ProposalChange::WatchTask {
                task_ref: "task:build".into(),
                notify_on: vec![TaskStatus::Running],
                expires_at_ms: 1,
            },
            ProposalChange::Remember {
                scope: MemoryScope::Global,
                key: "k".into(),
                value: "ok\u{1b}[2J".into(),
                memory_kind: "note".into(),
                supersedes: None,
                source_refs: vec![],
            },
            ProposalChange::Remember {
                scope: MemoryScope::Global,
                key: "k".into(),
                value: "x".repeat(MAX_PROPOSAL_VALUE + 1),
                memory_kind: "note".into(),
                supersedes: None,
                source_refs: vec![],
            },
            ProposalChange::Remember {
                scope: MemoryScope::Global,
                key: "k".into(),
                value: "v".into(),
                memory_kind: "secret".into(),
                supersedes: Some(0),
                source_refs: vec![],
            },
        ];
        for change in bad {
            assert!(!valid_proposal(&proposal(change.clone())), "{change:?}");
        }
        let wire = serde_json::json!({"type":"cognition_proposal","proposal":proposal(remember)});
        let mut extra = wire.clone();
        extra["proposal"]["change"]["approved"] = true.into();
        assert!(serde_json::from_value::<Reply>(extra).is_err());
        assert!(serde_json::from_value::<Reply>(wire).is_ok());
        let goal = GoalView {
            goal_id: "goal-1".into(),
            task_ref: "task:build".into(),
            notify_on: vec![TaskStatus::Succeeded],
            expires_at_ms: 1,
            origin: "explicit".into(),
        };
        assert!(valid_goal(&goal));
        assert!(!valid_goal(&GoalView {
            origin: "model".into(),
            ..goal
        }));
    }
    #[test]
    fn handoffs_and_receipts_are_strict() {
        let h = AgentHandoff {
            operation_id: "op-1".into(),
            context: notice().context,
            title: "检查构建失败".into(),
            goal: "找出 build 失败原因并给出最小修复。\n先只读。".into(),
        };
        assert!(valid_handoff(&h));
        for bad in [
            AgentHandoff {
                title: "a\nb".into(),
                ..h.clone()
            },
            AgentHandoff {
                goal: "x".repeat(MAX_HANDOFF_GOAL + 1),
                ..h.clone()
            },
            AgentHandoff {
                goal: "ok\u{1b}[2J".into(),
                ..h.clone()
            },
            AgentHandoff {
                operation_id: "op 1".into(),
                ..h.clone()
            },
        ] {
            assert!(!valid_handoff(&bad));
        }
        let created = serde_json::json!({"type":"agent_handoff_receipt","operation_id":"op-1",
            "outcome":{"outcome":"task_created","agent_task_id":"5f0c-ab"}});
        assert!(decode(&wire(created)).is_ok());
        let bad_id = serde_json::json!({"type":"agent_handoff_receipt","operation_id":"op-1",
            "outcome":{"outcome":"task_created","agent_task_id":"a b"}});
        assert!(decode(&wire(bad_id)).is_err());
        let status = serde_json::json!({"type":"agent_task_status","operation_id":"op-1",
            "agent_task_id":"t-1","state":"ready_for_review","validation":"passed"});
        assert!(decode(&wire(status)).is_ok());
        let mut extra = serde_json::json!({"type":"agent_task_status","operation_id":"op-1",
            "agent_task_id":"t-1","state":"completed","validation":"passed"});
        extra["merged"] = true.into();
        assert!(decode(&wire(extra)).is_err());
        let chain: Vec<HostFeature> = vec![
            HostFeature::WithdrawalResumeV1,
            HostFeature::DialogueHistoryV1,
            HostFeature::VoiceTextV1,
            HostFeature::CognitionNoticeV1,
            HostFeature::CognitionProposalV1,
            HostFeature::CognitionDelegationV1,
        ];
        assert!(valid_host_features(&chain));
        assert!(!valid_host_features(&[chain[0], chain[5]]));
    }
    #[test]
    fn proposal_and_goal_requests_need_identifiers() {
        let ctx = serde_json::to_value(notice().context).unwrap();
        let hex = "b".repeat(64);
        assert!(decode(&wire(serde_json::json!({"type":"cognition_proposal_approve","proposal_id":"p-1","context":ctx,"digest":hex}))).is_ok());
        assert!(decode(&wire(serde_json::json!({"type":"cognition_proposal_approve","proposal_id":"p-1","context":ctx,"digest":"short"}))).is_err());
        assert!(decode(&wire(
            serde_json::json!({"type":"cognition_proposal_decline","proposal_id":"p 1"})
        ))
        .is_err());
        assert!(decode(&wire(
            serde_json::json!({"type":"watch_task","context":ctx})
        ))
        .is_ok());
        assert!(decode(&wire(serde_json::json!({"type":"goal_list","context":ctx}))).is_ok());
        assert!(decode(&wire(
            serde_json::json!({"type":"goal_cancel","goal_id":"goal-1"})
        ))
        .is_ok());
        assert!(decode(&wire(
            serde_json::json!({"type":"goal_cancel","goal_id":"goal 1"})
        ))
        .is_err());
        assert!(valid_host_features(&[
            HostFeature::WithdrawalResumeV1,
            HostFeature::DialogueHistoryV1,
            HostFeature::VoiceTextV1,
            HostFeature::CognitionNoticeV1,
            HostFeature::CognitionProposalV1
        ]));
        assert!(!valid_host_features(&[
            HostFeature::WithdrawalResumeV1,
            HostFeature::DialogueHistoryV1,
            HostFeature::VoiceTextV1,
            HostFeature::CognitionProposalV1
        ]));
    }
    #[test]
    fn notice_acknowledgements_need_identifiers() {
        for kind in ["cognition_notice_displayed", "cognition_notice_dismissed"] {
            assert!(decode(&wire(serde_json::json!({"type":kind,"notice_id":"n-1"}))).is_ok());
            assert!(decode(&wire(serde_json::json!({"type":kind,"notice_id":"n 1"}))).is_err());
            assert!(decode(&wire(
                serde_json::json!({"type":kind,"notice_id":"n-1","extra":1})
            ))
            .is_err());
        }
    }
    fn wire(body: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"protocol_version":1,"event_id":"e","source_id":"h","source_seq":1,"boot_id":"boot","session_id":"session","body":body})).unwrap()
    }
    fn host() -> serde_json::Value {
        serde_json::json!({"id":"h","incarnation":1,"surface_id":"s","retirement":"native_presented"})
    }
    #[test]
    fn extended_host_handshake_is_opt_in_and_strictly_bounded() {
        assert!(decode(&wire(serde_json::json!({"type":"hello","host":host()}))).is_ok());
        assert!(decode(&wire(serde_json::json!({"type":"hello_with_features","host":host(),"features":["withdrawal_resume_v1"]}))).is_ok());
        for features in [
            serde_json::json!([]),
            serde_json::json!(["withdrawal_resume_v1", "withdrawal_resume_v1"]),
            serde_json::json!(["unknown"]),
        ] {
            assert!(decode(&wire(
                serde_json::json!({"type":"hello_with_features","host":host(),"features":features})
            ))
            .is_err());
        }
        let mut other = host();
        other["id"] = "other".into();
        assert!(decode(&wire(serde_json::json!({"type":"hello_with_features","host":other,"features":["withdrawal_resume_v1"]}))).is_err());
        assert!(decode(&wire(
            serde_json::json!({"type":"hello","host":host(),"features":[]})
        ))
        .is_err());
    }
    #[test]
    fn memory_management_metadata_is_an_optional_tail_feature() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            X11LossV1,
        ];
        let hello = |features: &[HostFeature]| {
            wire(
                serde_json::json!({"type":"hello_with_features","host":host(),"features":features}),
            )
        };
        assert!(decode(&hello(&features)).is_ok());
        features.push(MemoryManagementMetadataV1);
        assert!(decode(&hello(&features)).is_ok());
        let mut without_x11 = features.clone();
        without_x11.remove(5);
        assert!(decode(&hello(&without_x11)).is_ok());
        features.swap(5, 6);
        assert_eq!(
            decode(&hello(&features)).unwrap_err(),
            "invalid_host_features"
        );
    }
    #[test]
    fn previous_owner_diagnostics_keep_location_bounded() {
        assert!(decode(&wire(
            serde_json::json!({"type": "locate_previous_owner", "revision": 1})
        ))
        .is_ok());
        for body in [
            serde_json::json!({"type": "locate_previous_owner", "revision": 0}),
            serde_json::json!({"type": "locate_previous_owner", "revision": 1, "window_xid": 5}),
            serde_json::json!({"type": "x11_previous_owner_located", "request_id": "req", "binding_id": "binding", "location": {"workspaces": [3, 3], "output": null}}),
            serde_json::json!({"type": "x11_previous_owner_located", "request_id": "req", "binding_id": "binding", "location": {"workspaces": [], "output": null}}),
            serde_json::json!({"type": "x11_previous_owner_located", "request_id": "req", "binding_id": "binding", "location": {"workspaces": [33], "output": null}}),
            serde_json::json!({"type": "x11_previous_owner_located", "request_id": "req", "binding_id": "binding", "location": {"workspaces": [3], "output": "screen\nwork"}}),
        ] {
            assert!(decode(&wire(body)).is_err());
        }
        assert!(decode(&wire(serde_json::json!({"type": "x11_previous_owner_located", "request_id": "req", "binding_id": "binding", "location": {"workspaces": [1, 3, 32], "output": "DP-3"}}))).is_ok());
        assert!(serde_json::from_value::<Reply>(serde_json::json!({"type": "owner_diagnostics", "revision": 1, "wait": "disconnected", "can_locate": false, "token": null})).is_err());
    }
    #[test]
    fn history_feature_is_ordered_and_requests_are_bounded() {
        assert!(decode(&wire(serde_json::json!({"type":"hello_with_features","host":host(),"features":["withdrawal_resume_v1","dialogue_history_v1"]}))).is_ok());
        for features in [
            serde_json::json!(["dialogue_history_v1"]),
            serde_json::json!(["dialogue_history_v1", "withdrawal_resume_v1"]),
            serde_json::json!([
                "withdrawal_resume_v1",
                "dialogue_history_v1",
                "dialogue_history_v1"
            ]),
        ] {
            assert!(decode(&wire(
                serde_json::json!({"type":"hello_with_features","host":host(),"features":features})
            ))
            .is_err());
        }
        let context = serde_json::json!({"host_id":"h","pane_id":"p","task_id":null,"project_id":"a","revision":1});
        let request = |id: u64, before: serde_json::Value, context: serde_json::Value| {
            wire(
                serde_json::json!({"type":"dialogue_history","request_id":id,"context":context,"scope":"project","before":before}),
            )
        };
        assert!(decode(&request(1, serde_json::Value::Null, context.clone())).is_ok());
        assert!(decode(&request(1, "ab".repeat(32).into(), context.clone())).is_ok());
        assert!(decode(&request(0, serde_json::Value::Null, context.clone())).is_err());
        for cursor in ["AB".repeat(32), "ab".repeat(33), "../".into()] {
            assert!(decode(&request(1, cursor.into(), context.clone())).is_err());
        }
        let mut foreign = context.clone();
        foreign["pane_id"] = "".into();
        assert!(decode(&request(1, serde_json::Value::Null, foreign)).is_err());
        let mut unknown = serde_json::json!({"type":"dialogue_history","request_id":1,"context":context,"scope":"everything","before":null});
        assert!(decode(&wire(unknown.clone())).is_err());
        unknown["scope"] = "voice".into();
        unknown["include_text"] = true.into();
        assert!(decode(&wire(unknown)).is_err());
    }
    #[test]
    fn voice_text_feature_extends_history_and_requests_are_bounded() {
        assert!(valid_host_features(&[
            HostFeature::WithdrawalResumeV1,
            HostFeature::DialogueHistoryV1,
            HostFeature::VoiceTextV1
        ]));
        assert!(!valid_host_features(&[
            HostFeature::WithdrawalResumeV1,
            HostFeature::VoiceTextV1
        ]));
        let context = serde_json::json!({"host_id":"h","pane_id":"p","task_id":null,"project_id":"a","revision":1});
        let review = |id: u64, scope: serde_json::Value| {
            wire(
                serde_json::json!({"type":"voice_text_review","request_id":id,"context":context,"scope":scope}),
            )
        };
        assert!(decode(&review(1, serde_json::json!({"kind":"global"}))).is_ok());
        assert!(decode(&review(1, serde_json::json!({"kind":"project","id":"a"}))).is_ok());
        assert!(decode(&review(0, serde_json::json!({"kind":"global"}))).is_err());
        assert!(decode(&review(1, serde_json::json!({"kind":"project","id":"a b"}))).is_err());
        assert!(decode(&wire(
            serde_json::json!({"type":"voice_text_forget","request_id":1,"context":context})
        ))
        .is_ok());
        assert!(decode(&wire(serde_json::json!({"type":"voice_text_forget","request_id":1,"context":context,"text":"x"}))).is_err());
    }
    #[test]
    fn connection_and_intent_fields_cannot_be_omitted_zero_or_exhausted() {
        for kind in ["withdraw_intent", "resume_withdrawal"] {
            for intent in [0, u64::MAX] {
                let mut body =
                    serde_json::json!({"type":kind,"connection_nonce":"n","intent":intent});
                if kind == "withdraw_intent" {
                    body["previous_token"] = serde_json::Value::Null;
                }
                assert!(decode(&wire(body)).is_err());
            }
        }
        assert!(decode(&wire(
            serde_json::json!({"type":"resume_withdrawal","connection_nonce":"n","intent":1})
        ))
        .is_ok());
        assert!(decode(&wire(
            serde_json::json!({"type":"resume_withdrawal","intent":1})
        ))
        .is_err());
        assert!(decode(&wire(
            serde_json::json!({"type":"activate_host","connection_nonce":"x".repeat(129)})
        ))
        .is_err());
    }
    #[test]
    fn admission_metadata_rejects_bad_epochs_geometry_and_context() {
        let mut body = serde_json::json!({"type":"host_metadata","connection_nonce":"n","admission_epoch":1,"metadata":{"type":"focus","focused":true}});
        assert!(decode(&wire(body.clone())).is_ok());
        body["admission_epoch"] = 0.into();
        assert!(decode(&wire(body.clone())).is_err());
        body["admission_epoch"] = 1.into();
        body["metadata"] = serde_json::json!({"type":"geometry","revision":1,"viewport":{"x":0.,"y":0.,"width":-1.,"height":1.},"candidates":[],"exclusions":[]});
        assert!(decode(&wire(body.clone())).is_err());
        body["metadata"] = serde_json::json!({"type":"context_observed","context":{"host_id":"","pane_id":"p","task_id":null,"project_id":null,"revision":1}});
        assert!(decode(&wire(body.clone())).is_err());
        body["metadata"] =
            serde_json::json!({"type":"resume_withdrawal","intent":1,"connection_nonce":"n"});
        assert!(
            decode(&wire(body)).is_err(),
            "metadata cannot wrap ordered control or another scope"
        );
    }
    #[test]
    fn ready_node_preparation_feature_requires_proposals_and_delegation_and_downgrades() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            DialogueProgressV1,
            PlanNodePreparationV1,
        ];
        assert!(valid_host_features(&features));
        assert_eq!(
            serde_json::to_value(PlanNodePreparationV1).unwrap(),
            "plan_node_preparation_v1"
        );
        let mut missing = features.clone();
        missing.remove(5);
        assert!(!valid_host_features(&missing));
        let mut missing = features.clone();
        missing.remove(4);
        assert!(!valid_host_features(&missing));
        features.swap(6, 7);
        assert!(!valid_host_features(&features));
        features.swap(6, 7);
        features.push(PlanNodePreparationV1);
        assert!(!valid_host_features(&features));
        features.pop();
        features.pop();
        assert!(
            valid_host_features(&features),
            "dropping the unsupported tail preserves legacy negotiation"
        );
    }

    #[test]
    fn reviewed_repairs_require_legacy_repair_capability_before_the_evidence_tail() {
        use HostFeature::*;
        let capabilities = [
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            PlanRepairV1,
            PlanPreparedGoalEvidenceV1,
            PlanRepairEvidenceV1,
        ];
        assert!(valid_host_features(&capabilities));
        assert!(valid_host_features(&capabilities[..8]));
        let mut missing = capabilities.to_vec();
        missing.remove(6);
        assert!(!valid_host_features(&missing));
        let mut unordered = capabilities;
        unordered.swap(7, 8);
        assert!(!valid_host_features(&unordered));
        assert_eq!(
            serde_json::to_value(PlanRepairEvidenceV1).unwrap(),
            "plan_repair_evidence_v1"
        );
    }

    #[test]
    fn repair_proof_continuations_and_reviewed_proposals_require_exact_digests() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1, "event_id":"repair", "source_id":"host", "source_seq":1,
                "boot_id":"boot", "session_id":"session", "body":body
            }))
            .unwrap()
        };
        let context = serde_json::json!({
            "host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7
        });
        let page = serde_json::json!({"type":"plan_repair_proof_read","context":context,
            "plan_id":"plan","digest":"c".repeat(64),"offset":0});
        let initial = decode(&wire(page.clone())).unwrap().body;
        assert!(matches!(
            initial,
            Request::PlanRepairProofRead {
                repair_snapshot: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(initial).unwrap(), page);
        for (offset, snapshot) in [
            (0, Some("f".repeat(64))),
            (8, None),
            (1, Some("f".repeat(64))),
            (32, Some("f".repeat(64))),
            (16, Some("f".repeat(63))),
        ] {
            let mut invalid = page.clone();
            invalid["offset"] = offset.into();
            invalid["repair_snapshot"] = serde_json::json!(snapshot);
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut continuation = page;
        continuation["offset"] = 8.into();
        continuation["repair_snapshot"] = "d".repeat(64).into();
        assert!(decode(&wire(continuation)).is_ok());

        let mut prepare = serde_json::json!({"type":"plan_repair_propose_reviewed",
            "context":context,"plan_id":"plan","node_id":"verify",
            "evidence_digest":"c".repeat(64),"repair_digest":"e".repeat(64)});
        let request = decode(&wire(prepare.clone())).unwrap().body;
        assert!(matches!(request, Request::PlanRepairProposeReviewed { .. }));
        assert_eq!(serde_json::to_value(request).unwrap(), prepare);
        prepare["repair_digest"] = "f".repeat(63).into();
        assert!(decode(&wire(prepare)).is_err());
    }

    #[test]
    fn prepared_goal_evidence_feature_requires_delegation_in_the_negotiated_tail() {
        use HostFeature::*;
        let features = [
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            CognitionDelegationV1,
            PlanNodePreparationV1,
            PlanPreparedGoalEvidenceV1,
        ];
        assert!(valid_host_features(&features));
        assert!(valid_host_features(&features[..7]));
        assert_eq!(
            serde_json::to_value(PlanPreparedGoalEvidenceV1).unwrap(),
            "plan_prepared_goal_evidence_v1"
        );
        let mut unscoped = features.to_vec();
        unscoped.remove(5);
        assert!(!valid_host_features(&unscoped));
        let mut out_of_order = features;
        out_of_order.swap(6, 7);
        assert!(!valid_host_features(&out_of_order));
    }

    #[test]
    fn prepared_goal_proof_page_preserves_legacy_wire_shape_and_omits_goal_material() {
        let legacy = serde_json::json!({
            "type": "plan_proof_page",
            "plan_id": "plan",
            "context": {"host_id":"host","pane_id":"pane","project_id":"project","task_id":null,"revision":3},
            "digest": "f".repeat(64),
            "offset": 0,
            "nodes": [{"node_id":"build","operation_id":"operation","state":"unknown"}],
            "next_offset": null,
        });
        let page = serde_json::from_value::<Reply>(legacy.clone()).unwrap();
        assert!(matches!(
            page,
            Reply::PlanProofPage {
                prepared_goal_checks: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(page).unwrap(), legacy);

        let mut current = legacy;
        current["prepared_goal_checks"] = serde_json::json!([
            {"node_id":"build","operation_id":"operation","verdict":"mismatch"}
        ]);
        let page = serde_json::from_value::<Reply>(current.clone()).unwrap();
        assert!(matches!(
            &page,
            Reply::PlanProofPage { prepared_goal_checks: Some(checks), .. }
                if checks.len() == 1 && checks[0].verdict == PreparedGoalVerdict::Mismatch
        ));
        assert_eq!(serde_json::to_value(page).unwrap(), current);

        let mut invalid = current.clone();
        invalid["prepared_goal_checks"][0]["saved_goal_digest"] = "digest".into();
        assert!(serde_json::from_value::<Reply>(invalid).is_err());
        current["prepared_goal_checks"][0]["verdict"] = "accepted".into();
        assert!(serde_json::from_value::<Reply>(current).is_err());
    }

    #[test]
    fn ready_node_preparation_request_is_exact_bounded_and_not_approval() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1, "event_id":"prepare", "source_id":"host", "source_seq":1,
                "boot_id":"boot", "session_id":"session", "body":body
            }))
            .unwrap()
        };
        let request = serde_json::json!({"type":"plan_prepare_node", "request_id":"request-1",
            "context":{"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7},
            "plan_id":"plan-1","node_id":"ready-node","evidence_digest":"a".repeat(64)});
        let body = decode(&wire(request.clone())).unwrap().body;
        assert!(matches!(body, Request::PlanPrepareNode { .. }));
        assert_eq!(serde_json::to_value(body).unwrap(), request);
        for (field, value) in [
            ("request_id", serde_json::json!("bad request")),
            ("plan_id", serde_json::json!("bad plan")),
            ("node_id", serde_json::json!(" ")),
            ("node_id", serde_json::json!("x".repeat(193))),
            ("node_id", serde_json::json!("ready\nother")),
            ("evidence_digest", serde_json::json!("A".repeat(64))),
            ("evidence_digest", serde_json::json!("a".repeat(63))),
        ] {
            let mut invalid = request.clone();
            invalid[field] = value;
            assert!(decode(&wire(invalid)).is_err(), "{field}");
        }
        let mut invalid = request.clone();
        invalid["context"]["host_id"] = serde_json::json!("wrong host");
        assert!(decode(&wire(invalid)).is_err());
        let mut invalid = request.clone();
        invalid["selection_id"] = serde_json::json!("implicit-approval");
        assert!(decode(&wire(invalid)).is_err());
        let mut invalid = request;
        invalid.as_object_mut().unwrap().remove("evidence_digest");
        assert!(decode(&wire(invalid)).is_err());
    }

    #[test]
    fn ready_node_preparation_reply_requires_exact_positive_payload_and_handoff_text_bounds() {
        let context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            project_id: Some("project".into()),
            task_id: None,
            revision: 7,
        };
        let prepared = PreparedPlanNode {
            selection_id: "selection-1".into(),
            proposal_id: "proposal-1".into(),
            title: "Review this ready node".into(),
            goal: "Proposed work\nNo execution has started".into(),
        };
        let result = |status: &str, prepared| Reply::PlanNodePreparationResult {
            request_id: "request-1".into(),
            context: context.clone(),
            plan_id: "plan-1".into(),
            node_id: "ready-node".into(),
            evidence_digest: "a".repeat(64),
            status: status.into(),
            prepared,
        };
        let positive = result("plan_node_prepared", Some(prepared.clone()));
        assert!(valid_plan_node_preparation_result(&positive));
        let encoded = serde_json::to_value(&positive).unwrap();
        assert_eq!(encoded["type"], "plan_node_preparation_result");
        assert_eq!(serde_json::from_value::<Reply>(encoded).unwrap(), positive);
        assert!(!valid_plan_node_preparation_result(&result(
            "plan_node_prepared",
            None
        )));
        assert!(valid_plan_node_preparation_result(&result(
            "plan_not_ready",
            None
        )));
        assert!(!valid_plan_node_preparation_result(&result(
            "plan_not_ready",
            Some(prepared.clone())
        )));
        for node in [
            PreparedPlanNode {
                selection_id: "bad id".into(),
                ..prepared.clone()
            },
            PreparedPlanNode {
                proposal_id: "".into(),
                ..prepared.clone()
            },
            PreparedPlanNode {
                title: "line\nbreak".into(),
                ..prepared.clone()
            },
            PreparedPlanNode {
                title: "x".repeat(MAX_HANDOFF_TITLE + 1),
                ..prepared.clone()
            },
            PreparedPlanNode {
                goal: "x".repeat(MAX_HANDOFF_GOAL + 1),
                ..prepared.clone()
            },
            PreparedPlanNode {
                goal: "bad\0text".into(),
                ..prepared.clone()
            },
        ] {
            assert!(!valid_prepared_plan_node(&node));
            assert!(!valid_plan_node_preparation_result(&result(
                "plan_node_prepared",
                Some(node)
            )));
        }
        assert!(valid_prepared_plan_node(&PreparedPlanNode {
            title: "x".repeat(MAX_HANDOFF_TITLE),
            goal: "x".repeat(MAX_HANDOFF_GOAL),
            ..prepared.clone()
        }));
        let mut unknown = serde_json::to_value(prepared).unwrap();
        unknown["operation_id"] = serde_json::json!("not-a-handoff-yet");
        assert!(serde_json::from_value::<PreparedPlanNode>(unknown).is_err());
    }
}

#[cfg(test)]
mod reviewed_repair_tests {
    use super::*;
    #[test]
    fn plan_repair_feature_requires_delegation_and_stays_last() {
        use HostFeature::*;
        let mut features = vec![
            WithdrawalResumeV1,
            DialogueHistoryV1,
            VoiceTextV1,
            CognitionNoticeV1,
            CognitionProposalV1,
            MemoryManagementMetadataV1,
            MemoryTypedV1,
            PlanRepairV1,
        ];
        assert!(!valid_host_features(&features));
        features.insert(5, CognitionDelegationV1);
        assert!(valid_host_features(&features));
        let n = features.len();
        features.swap(n - 2, n - 1);
        assert!(!valid_host_features(&features));
        features.swap(n - 2, n - 1);
        features.pop();
        assert!(valid_host_features(&features));
    }

    #[test]
    fn plan_repair_proposal_is_bounded_explicit_and_not_an_approval() {
        let wire = |body: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({
                "protocol_version":1, "event_id":"repair", "source_id":"host", "source_seq":1,
                "boot_id":"boot", "session_id":"session", "body":body
            }))
            .unwrap()
        };
        let request = serde_json::json!({"type":"plan_repair_propose",
            "context":{"host_id":"host","pane_id":"pane","task_id":null,"project_id":"project","revision":7},
            "plan_id":"plan-1", "node_id":"verify", "evidence_digest":"a".repeat(64)});
        let decoded = decode(&wire(request.clone())).unwrap();
        assert!(matches!(decoded.body, Request::PlanRepairPropose { .. }));
        assert_eq!(serde_json::to_value(decoded.body).unwrap(), request);
        for (field, value) in [
            ("plan_id", serde_json::json!("foreign plan")),
            ("node_id", serde_json::json!(" ")),
            ("node_id", serde_json::json!("v".repeat(193))),
            ("node_id", serde_json::json!("verify\nother")),
            ("evidence_digest", serde_json::json!("a".repeat(63))),
            ("evidence_digest", serde_json::json!("z".repeat(64))),
        ] {
            let mut invalid = request.clone();
            invalid[field] = value;
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut invalid = request.clone();
        invalid["context"]["host_id"] = serde_json::json!("foreign host");
        assert!(decode(&wire(invalid)).is_err());
        for field in ["goal", "approval", "operation_id", "proposal_id"] {
            let mut invalid = request.clone();
            invalid[field] = serde_json::json!("not granted");
            assert!(decode(&wire(invalid)).is_err());
        }
        let mut oversized = request.clone();
        oversized["node_id"] = serde_json::json!("v".repeat(192));
        assert!(decode(&wire(oversized)).is_ok());
    }
}
