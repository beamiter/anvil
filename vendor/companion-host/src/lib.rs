//! One GUI-owned Eva adapter. Transport work never runs on the rendering thread.
//! A native presentation acknowledgement is not a compositor scanout guarantee.
pub mod conversation_switch;
pub mod dialogue_save;
pub mod expressions;
pub mod handoff;
pub mod history;
pub mod mouse_follow;
pub mod notice;
pub mod owner_diagnostics;
mod plan_messages;
pub mod proposal;
mod provider_card;
pub use companion_client::plan_selection;
pub mod plan_draft;
pub mod plan_work_card;
pub use companion_client::plans as plan_review;
pub mod pty_session;
pub mod shell_identity;
pub mod voice_text;
#[cfg(target_os = "linux")]
pub mod wayland_owner;
pub mod work_card;
pub mod workspace_review;
pub use companion_core::geometry::{choose, Placement};
pub use companion_protocol::*;
pub use dialogue_save::DialogueSave;
pub use eva_character_atlas as atlas;
use std::{
    io,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    sync::{mpsc, Arc},
    time::Duration,
};

/// Explicit opt-in. A failed shared connection must never revive the legacy pet.
/// Fallback task identity when no globally unique execution ID is available.
/// A restored pane UUID plus a reset terminal counter alone is NOT a task ID.
pub fn host_scoped_task_id(host_id: &str, pane_id: &str, sequence: u64) -> String {
    format!("{host_id}-{pane_id}-{sequence}")
}

pub fn shared_mode_requested() -> bool {
    std::env::var("EVA_COMPANION_MODE").as_deref() == Ok("shared")
}

/// A cancelling Escape belongs to the dialog through release and focus loss.
/// Unknown/synthetic blur release is conservative: consume one focused cycle
/// rather than forwarding a held repeat into newly restored terminal work.
#[derive(Debug, Default)]
pub struct CancelKeyLease {
    state: CancelKeyState,
}
#[derive(Debug, Default)]
enum CancelKeyState {
    #[default]
    Idle,
    Held,
    Released,
    AwaitingRelease,
}
#[derive(Debug, PartialEq, Eq)]
pub enum CancelKeyAction {
    Pass,
    Cancel,
    Suppress,
}
impl CancelKeyLease {
    pub fn press(&mut self, available: bool, repeat: bool) -> CancelKeyAction {
        match self.state {
            CancelKeyState::Held | CancelKeyState::AwaitingRelease => {
                return CancelKeyAction::Suppress
            }
            CancelKeyState::Released if repeat => {
                self.state = CancelKeyState::Held;
                return CancelKeyAction::Suppress;
            }
            _ => self.state = CancelKeyState::Idle,
        }
        if available && !repeat {
            self.state = CancelKeyState::Held;
            CancelKeyAction::Cancel
        } else {
            CancelKeyAction::Pass
        }
    }
    pub fn release(&mut self, focused: bool) -> bool {
        if matches!(self.state, CancelKeyState::Idle) {
            return false;
        }
        self.state = if focused {
            CancelKeyState::Released
        } else {
            CancelKeyState::AwaitingRelease
        };
        true
    }
    pub fn focus_lost(&mut self) {
        if !matches!(self.state, CancelKeyState::Idle) {
            self.state = CancelKeyState::AwaitingRelease;
        }
    }
    pub fn other_input(&mut self) {
        if matches!(self.state, CancelKeyState::Released) {
            self.state = CancelKeyState::Idle;
        }
    }
}

#[derive(Debug)]
struct WithdrawalAttempt {
    intent: u64,
    previous_token: Option<Token>,
    sent: bool,
    ready: bool,
    resume_requested: bool,
    resume_sent: bool,
}
#[derive(Debug)]
pub struct HostGate {
    modern: bool,
    connection_nonce: Option<String>,
    admitted: bool,
    admission_epoch: u64,
    admission_generation: u64,
    activation_sent: bool,
    last_intent: u64,
    withdrawal: Option<WithdrawalAttempt>,
    reclose_after_resume: bool,
    host: Host,
    boot: Option<String>,
    token: Option<Token>,
    retired: Option<(Token, u64)>,
    retirement_submitted: bool,
    retirement_accepted: Option<Token>,
    withdrawal_accepted: bool,
    drawn: Option<(Token, u64)>,
    presented: Option<Token>,
    frame: u64,
    revision: u64,
    connection_generation: u64,
    pose: String,
    work_pose_supported: bool,
    local_calm_idle: bool,
    work_context: Option<ContextRef>,
    local_work: Option<(u64, TaskStatus)>,
    pending_work_position: bool,
    work_pose: Option<TaskStatus>,
    skin: String,
    motion: String,
    status: String,
    quiet: bool,
    night: bool,
    operation_error: Option<String>,
    history_supported: bool,
    transferred_dialogue_history_supported: bool,
    voice_text_supported: bool,
    notices_supported: bool,
    proposals_supported: bool,
    delegation_supported: bool,
    agent_task_progress_supported: bool,
    project_notices_supported: bool,
    terminal_host_notices_supported: bool,
    plan_validation_notices_supported: bool,
    retained_plan_reports_supported: bool,
    plan_report_retention_supported: bool,
    plan_report_release_supported: bool,
    plan_recovery_supported: bool,
    plan_report_recovery_supported: bool,
    conversation_supported: bool,
    conversation_sources_supported: bool,
    conversation_compaction_supported: bool,
    provider_controls_supported: bool,
    proactivity_supported: bool,
    conversation_transfer_supported: bool,
    dialogue_progress_supported: bool,
    memory_management_metadata_supported: bool,
    memory_confidence_supported: bool,
    memory_typed_supported: bool,
    plan_repair_supported: bool,
    plan_node_preparation_supported: bool,
    plan_prepared_goal_evidence_supported: bool,
    plan_repair_evidence_supported: bool,
    plan_report_procedure_supported: bool,
    workspace_context_supported: bool,
    owner_diagnostics_supported: bool,
    #[cfg(target_os = "linux")]
    wayland_owner_supported: bool,
}
impl HostGate {
    pub fn new(host: Host) -> Self {
        Self {
            modern: false,
            connection_nonce: None,
            admitted: false,
            admission_epoch: 0,
            admission_generation: 0,
            activation_sent: false,
            last_intent: 0,
            withdrawal: None,
            reclose_after_resume: false,
            host,
            boot: None,
            token: None,
            retired: None,
            retirement_submitted: false,
            retirement_accepted: None,
            withdrawal_accepted: false,
            drawn: None,
            presented: None,
            frame: 0,
            revision: 0,
            connection_generation: 0,
            pose: "idle".into(),
            work_pose_supported: false,
            local_calm_idle: false,
            work_context: None,
            local_work: None,
            pending_work_position: false,
            work_pose: None,
            skin: "cat".into(),
            motion: "calm".into(),
            status: "Eva disconnected — shared body hidden".into(),
            quiet: false,
            night: false,
            operation_error: None,
            history_supported: false,
            transferred_dialogue_history_supported: false,
            voice_text_supported: false,
            notices_supported: false,
            proposals_supported: false,
            delegation_supported: false,
            agent_task_progress_supported: false,
            project_notices_supported: false,
            terminal_host_notices_supported: false,
            plan_validation_notices_supported: false,
            retained_plan_reports_supported: false,
            plan_report_retention_supported: false,
            plan_report_release_supported: false,
            plan_recovery_supported: false,
            plan_report_recovery_supported: false,
            conversation_supported: false,
            conversation_sources_supported: false,
            conversation_compaction_supported: false,
            provider_controls_supported: false,
            proactivity_supported: false,
            conversation_transfer_supported: false,
            dialogue_progress_supported: false,
            memory_management_metadata_supported: false,
            memory_confidence_supported: false,
            memory_typed_supported: false,
            plan_repair_supported: false,
            plan_node_preparation_supported: false,
            plan_prepared_goal_evidence_supported: false,
            plan_repair_evidence_supported: false,
            plan_report_procedure_supported: false,
            workspace_context_supported: false,
            owner_diagnostics_supported: false,
            #[cfg(target_os = "linux")]
            wayland_owner_supported: false,
        }
    }
    /// The current connection negotiated `CognitionDelegationV1`.
    pub fn delegation_supported(&self) -> bool {
        self.delegation_supported
    }
    pub fn provider_controls_supported(&self) -> bool {
        self.provider_controls_supported
    }
    pub fn conversation_supported(&self) -> bool {
        self.conversation_supported
    }
    pub fn conversation_transfer_supported(&self) -> bool {
        self.conversation_transfer_supported
    }
    /// The current connection negotiated `CognitionProposalV1`.
    pub fn proposals_supported(&self) -> bool {
        self.proposals_supported
    }
    pub fn proactivity_supported(&self) -> bool {
        self.proactivity_supported
    }
    pub fn plan_report_recovery_supported(&self) -> bool {
        self.plan_report_recovery_supported
    }
    pub fn plan_recovery_supported(&self) -> bool {
        self.plan_recovery_supported
    }
    pub fn plan_report_release_supported(&self) -> bool {
        self.plan_report_release_supported
    }
    pub fn plan_report_retention_supported(&self) -> bool {
        self.plan_report_retention_supported
    }
    pub fn retained_plan_reports_supported(&self) -> bool {
        self.retained_plan_reports_supported
    }
    pub fn agent_task_progress_supported(&self) -> bool {
        self.agent_task_progress_supported
    }
    /// The current connection negotiated `CognitionNoticeV1`.
    pub fn notices_supported(&self) -> bool {
        self.notices_supported
    }
    /// The current connection negotiated `VoiceTextV1`.
    pub fn voice_text_supported(&self) -> bool {
        self.voice_text_supported
    }
    /// The current connection negotiated `DialogueHistoryV1`.
    pub fn history_supported(&self) -> bool {
        self.history_supported
    }
    pub fn transferred_dialogue_history_supported(&self) -> bool {
        self.transferred_dialogue_history_supported
    }
    /// Whether the current connection can review confidence assessments.
    pub fn memory_confidence_supported(&self) -> bool {
        self.memory_confidence_supported
    }
    /// Whether the current coordinator supports reviewed typed memory edits.
    pub fn memory_typed_supported(&self) -> bool {
        self.memory_typed_supported
    }
    /// Explicit procedure reviews from opened retained reports are negotiated.
    pub fn plan_report_procedure_supported(&self) -> bool {
        self.plan_report_procedure_supported
    }
    /// Attempt-bound repair proof is available on this negotiated connection.
    pub fn plan_repair_evidence_supported(&self) -> bool {
        self.plan_repair_evidence_supported
    }
    /// Explicit ready-node preparation on this negotiated connection.
    pub fn plan_prepared_goal_evidence_supported(&self) -> bool {
        self.plan_prepared_goal_evidence_supported
    }
    pub fn plan_repair_supported(&self) -> bool {
        self.plan_repair_supported
    }
    pub fn plan_node_preparation_supported(&self) -> bool {
        self.plan_node_preparation_supported
    }
    pub fn workspace_context_supported(&self) -> bool {
        self.workspace_context_supported
    }
    pub fn withdrawal_accepted(&self) -> bool {
        if self.modern {
            self.withdrawal
                .as_ref()
                .is_some_and(|w| w.ready && !w.resume_requested)
        } else {
            self.withdrawal_accepted
        }
    }
    pub fn new_modern(host: Host) -> Self {
        Self {
            modern: true,
            ..Self::new(host)
        }
    }
    pub fn admission_generation(&self) -> u64 {
        self.admission_generation
    }
    pub fn resuming_withdrawal(&self) -> bool {
        self.withdrawal.as_ref().is_some_and(|w| w.resume_requested)
    }
    pub fn withdrawal_pending(&self) -> bool {
        self.withdrawal.is_some()
    }
    fn begin_withdrawal(&mut self) {
        self.bind_work_context(None);
        if self.withdrawal.as_ref().is_some_and(|w| w.resume_requested) {
            self.reclose_after_resume = true;
            return;
        }
        if self.withdrawal.is_none() {
            let Some(intent) = self
                .last_intent
                .checked_add(1)
                .filter(|n| *n < u64::MAX - 1024)
            else {
                self.operation_error = Some("withdrawal intent counter exhausted".into());
                return;
            };
            self.last_intent = intent;
            self.withdrawal = Some(WithdrawalAttempt {
                intent,
                previous_token: self.possible_body_token().cloned(),
                sent: false,
                ready: false,
                resume_requested: false,
                resume_sent: false,
            });
        }
        self.drawn = None;
        self.presented = None;
    }
    fn cancel_withdrawal(&mut self) {
        self.reclose_after_resume = false;
        if let Some(withdrawal) = self.withdrawal.as_mut() {
            withdrawal.resume_requested = true;
        }
    }
    fn next_control(&mut self) -> Option<Request> {
        let nonce = self.connection_nonce.clone()?;
        if let Some(withdrawal) = self.withdrawal.as_mut() {
            if !withdrawal.sent {
                withdrawal.sent = true;
                return Some(Request::WithdrawIntent {
                    connection_nonce: nonce,
                    intent: withdrawal.intent,
                    previous_token: withdrawal.previous_token.clone(),
                });
            }
            if withdrawal.ready && withdrawal.resume_requested && !withdrawal.resume_sent {
                withdrawal.resume_sent = true;
                return Some(Request::ResumeWithdrawal {
                    connection_nonce: nonce,
                    intent: withdrawal.intent,
                });
            }
        } else if !self.admitted
            && !self.activation_sent
            && self.retired.as_ref().is_none_or(|(token, _)| {
                self.retirement_submitted && self.retirement_accepted(token)
            })
        {
            self.activation_sent = true;
            return Some(Request::ActivateHost {
                connection_nonce: nonce,
            });
        }
        None
    }
    fn modern_ack_matches(&self, nonce: &str, host: &str, incarnation: u64, surface: &str) -> bool {
        self.modern
            && self.connection_nonce.as_deref() == Some(nonce)
            && self.host.id == host
            && self.host.incarnation == incarnation
            && self.host.surface_id == surface
    }
    fn retirement_matches(&self, token: Option<&Token>) -> bool {
        self.token.is_none()
            && match token {
                Some(token) => self.retirement_submitted && self.retirement_accepted(token),
                None => self.possible_body_token().is_none(),
            }
    }
    pub fn retirement_accepted(&self, token: &Token) -> bool {
        self.retirement_accepted.as_ref() == Some(token)
    }
    pub fn possible_body_token(&self) -> Option<&Token> {
        self.token.as_ref().or_else(|| {
            self.retired
                .as_ref()
                .map(|(t, _)| t)
                .filter(|t| !self.retirement_accepted(t))
        })
    }
    pub fn host_id(&self) -> &str {
        &self.host.id
    }
    pub fn connection_generation(&self) -> u64 {
        self.connection_generation
    }
    /// Latest accepted control connection as observed by poll. This is not
    /// admission permission or evidence that any possible body was removed.
    pub fn has_connection(&self) -> bool {
        self.boot.is_some() && (!self.modern || self.connection_nonce.is_some())
    }
    pub fn admits_work_card(&self) -> bool {
        self.has_connection() && self.admitted && self.withdrawal.is_none()
    }
    pub fn token(&self) -> Option<&Token> {
        if self.modern && (!self.admitted || self.withdrawal.is_some()) {
            return None;
        }
        self.token.as_ref()
    }
    /// An accepted task cue is valid only while this window owns the body.
    pub fn work_pose(&self) -> Option<TaskStatus> {
        self.token()?;
        self.work_pose
    }

    /// Set only by the accepted handshake. The renderer still checks visibility,
    /// the current pose, effective motion and the system accessibility setting.
    pub fn local_calm_idle(&self) -> bool {
        self.local_calm_idle
    }

    /// Geometry may retain a still-safe task position for an intermediate
    /// marker-free paint. This is not authority to show a task result.
    pub fn holds_work_position(&self) -> bool {
        self.token().is_some() && (self.work_pose.is_some() || self.pending_work_position)
    }

    /// A newer local fact can invalidate the previous badge immediately.
    /// Only a matching coordinator snapshot can publish its replacement.
    fn observe_local_work(&mut self, task: &str, revision: u64, status: TaskStatus) {
        if !self.work_pose_supported
            || !self.admits_work_card()
            || self
                .work_context
                .as_ref()
                .and_then(|c| c.task_id.as_deref())
                != Some(task)
            || self.local_work.is_some_and(|(last, _)| revision < last)
        {
            return;
        }
        self.local_work = Some((revision, status));
        if self.work_pose.is_some_and(|old| old != status) {
            self.work_pose = None;
            self.pending_work_position = true;
            self.pose = "idle".into();
        }
    }

    fn bind_work_context(&mut self, context: Option<&ContextRef>) {
        if self.work_context.as_ref() != context {
            self.work_context = context.cloned();
            self.local_work = None;
            self.pending_work_position = false;
            if self.work_pose.take().is_some() {
                self.pose = "idle".into();
            }
        }
    }

    pub fn pose(&self) -> &str {
        &self.pose
    }
    pub fn skin(&self) -> &str {
        &self.skin
    }
    pub fn motion(&self) -> &str {
        &self.motion
    }
    pub fn quiet(&self) -> bool {
        self.quiet
    }
    pub fn night(&self) -> bool {
        self.night
    }
    pub fn operation_error(&self) -> Option<&str> {
        self.operation_error.as_deref()
    }
    pub fn status(&self) -> &str {
        &self.status
    }
    pub fn pending_retirement(&self) -> bool {
        self.retired.is_some() && !self.retirement_submitted && self.boot.is_some()
    }
    /// Identity of the still-required native clearance, including its frame
    /// boundary. A renderer must re-arm when this changes, even if it never
    /// observed an intervening frame with `pending_retirement() == false`.
    pub fn pending_retirement_boundary(&self) -> Option<(&Token, u64)> {
        if !self.pending_retirement() {
            return None;
        }
        self.retired.as_ref().map(|(token, after)| (token, *after))
    }
    pub fn begin_frame(&mut self, serial: u64) {
        self.frame = self.frame.max(serial);
    }
    fn matches_host(&self, t: &Token) -> bool {
        t.host_id == self.host.id
            && t.incarnation == self.host.incarnation
            && t.surface_id == self.host.surface_id
    }
    pub fn accepts_callback(&self, t: &Token) -> bool {
        self.token() == Some(t) && self.boot.as_deref() == Some(t.boot_id.as_str())
    }
    pub fn body_submitted(&mut self, serial: u64) {
        if let Some(token) = self.token.clone() {
            self.drawn = Some((token, serial));
        }
    }
    /// The admitted body still needs a native presentation receipt. This is
    /// separate from drawing and must not be cleared by a timer or a grant.
    pub fn body_presentation_pending(&self) -> bool {
        self.retired.is_none()
            && self
                .token()
                .is_some_and(|token| self.presented.as_ref() != Some(token))
    }
    pub fn disconnect(&mut self) {
        self.work_pose_supported = false;
        self.local_calm_idle = false;
        self.bind_work_context(None);
        self.history_supported = false;
        self.transferred_dialogue_history_supported = false;
        self.voice_text_supported = false;
        self.notices_supported = false;
        self.proposals_supported = false;
        self.proactivity_supported = false;
        self.delegation_supported = false;
        self.plan_repair_supported = false;
        self.plan_node_preparation_supported = false;
        self.plan_prepared_goal_evidence_supported = false;
        self.plan_repair_evidence_supported = false;
        self.plan_report_procedure_supported = false;
        self.agent_task_progress_supported = false;
        self.project_notices_supported = false;
        self.terminal_host_notices_supported = false;
        self.plan_validation_notices_supported = false;
        self.retained_plan_reports_supported = false;
        self.plan_report_retention_supported = false;
        self.plan_report_release_supported = false;
        self.plan_recovery_supported = false;
        self.plan_report_recovery_supported = false;
        self.conversation_supported = false;
        self.conversation_sources_supported = false;
        self.conversation_compaction_supported = false;
        self.provider_controls_supported = false;
        self.conversation_transfer_supported = false;
        self.dialogue_progress_supported = false;
        self.memory_management_metadata_supported = false;
        self.memory_confidence_supported = false;
        self.memory_typed_supported = false;
        self.workspace_context_supported = false;
        self.owner_diagnostics_supported = false;
        #[cfg(target_os = "linux")]
        {
            self.wayland_owner_supported = false;
        }
        self.connection_nonce = None;
        self.admitted = false;
        self.admission_epoch = 0;
        self.activation_sent = false;
        if let Some(withdrawal) = self.withdrawal.as_mut() {
            withdrawal.sent = false;
            withdrawal.ready = false;
            withdrawal.resume_sent = false;
        }
        self.drawn = None;
        self.presented = None;
        if let Some(t) = self.token.take() {
            self.retired = Some((t, self.frame));
        }
        self.retirement_submitted = false;
        self.boot = None;
        self.status = "Eva disconnected — shared body hidden".into();
    }
    pub fn receive(&mut self, reply: Reply) -> Option<Request> {
        match reply {
            Reply::HostAccepted {
                boot_id,
                features,
                connection_nonce,
                ..
            } if self.modern => {
                if !valid_host_features(&features) || !identifier(&connection_nonce) {
                    self.disconnect();
                    self.status = "Eva host capabilities unavailable".into();
                    return None;
                }
                self.bind_work_context(None);
                self.work_pose_supported = features.contains(&HostFeature::WorkPoseV1);
                self.local_calm_idle = features.contains(&HostFeature::LocalCalmIdleV1);
                self.history_supported = features.contains(&HostFeature::DialogueHistoryV1);
                self.transferred_dialogue_history_supported =
                    features.contains(&HostFeature::TransferredDialogueHistoryV1);
                self.voice_text_supported = features.contains(&HostFeature::VoiceTextV1);
                self.notices_supported = features.contains(&HostFeature::CognitionNoticeV1);
                self.proposals_supported = features.contains(&HostFeature::CognitionProposalV1);
                self.proactivity_supported = features.contains(&HostFeature::ProactivityControlsV1);
                self.delegation_supported = features.contains(&HostFeature::CognitionDelegationV1);
                self.plan_report_recovery_supported =
                    features.contains(&HostFeature::PlanReportRecoveryV1);
                self.plan_recovery_supported = features.contains(&HostFeature::PlanRecoveryV1);
                self.plan_report_release_supported =
                    features.contains(&HostFeature::PlanReportReleaseV1);
                self.plan_report_retention_supported =
                    features.contains(&HostFeature::PlanReportRetentionV1);
                self.retained_plan_reports_supported =
                    features.contains(&HostFeature::RetainedPlanReportsV1);
                self.agent_task_progress_supported =
                    features.contains(&HostFeature::AgentTaskProgressV1);
                self.project_notices_supported = features.contains(&HostFeature::ProjectNoticesV1);
                self.terminal_host_notices_supported =
                    features.contains(&HostFeature::TerminalHostNoticesV1);
                self.plan_validation_notices_supported =
                    features.contains(&HostFeature::PlanValidationNoticesV1);
                self.provider_controls_supported =
                    features.contains(&HostFeature::ProviderControlsV1);
                self.conversation_supported =
                    features.contains(&HostFeature::ConversationContextV1);
                self.conversation_sources_supported =
                    features.contains(&HostFeature::ConversationSourcesV1);
                self.conversation_compaction_supported =
                    features.contains(&HostFeature::ConversationCompactionV1);
                self.conversation_transfer_supported =
                    features.contains(&HostFeature::ConversationTransferV1);
                self.dialogue_progress_supported =
                    features.contains(&HostFeature::DialogueProgressV1);
                self.memory_management_metadata_supported =
                    features.contains(&HostFeature::MemoryManagementMetadataV1);
                self.memory_confidence_supported =
                    features.contains(&HostFeature::MemoryConfidenceV1);
                self.memory_typed_supported = features.contains(&HostFeature::MemoryTypedV1);
                self.plan_repair_supported = features.contains(&HostFeature::PlanRepairV1);
                self.plan_node_preparation_supported =
                    features.contains(&HostFeature::PlanNodePreparationV1);
                self.plan_report_procedure_supported =
                    features.contains(&HostFeature::PlanReportProcedureV1);
                self.plan_repair_evidence_supported =
                    features.contains(&HostFeature::PlanRepairEvidenceV1);
                self.plan_prepared_goal_evidence_supported =
                    features.contains(&HostFeature::PlanPreparedGoalEvidenceV1);
                self.workspace_context_supported =
                    features.contains(&HostFeature::WorkspaceContextV1);
                self.owner_diagnostics_supported =
                    features.contains(&HostFeature::OwnerDiagnosticsV1);
                #[cfg(target_os = "linux")]
                {
                    self.wayland_owner_supported =
                        features.contains(&HostFeature::WaylandOwnerLocationV1);
                }
                self.connection_generation = self.connection_generation.saturating_add(1);
                self.admission_generation = self.admission_generation.saturating_add(1);
                self.admitted = false;
                self.admission_epoch = 0;
                self.activation_sent = false;
                self.connection_nonce = Some(connection_nonce);
                if let Some((_, after)) = self.retired.as_mut() {
                    // Reconcile the old exact token with a clearance begun
                    // after this new connection was accepted, never by
                    // relabelling a delayed old native callback.
                    *after = self.frame;
                    self.retirement_submitted = false;
                }
                if let Some(withdrawal) = self.withdrawal.as_mut() {
                    withdrawal.sent = false;
                    withdrawal.ready = false;
                    withdrawal.resume_sent = false;
                }
                if self.boot.as_ref() != Some(&boot_id) {
                    self.token = None;
                    self.revision = 0;
                }
                self.boot = Some(boot_id);
                self.status = "Eva connected — verifying host admission".into();
            }
            Reply::HostActivated {
                connection_nonce,
                host_id,
                incarnation,
                surface_id,
                admission_epoch,
            } if self.modern_ack_matches(&connection_nonce, &host_id, incarnation, &surface_id)
                && self.activation_sent
                && admission_epoch > 0
                && admission_epoch >= self.admission_epoch =>
            {
                if !self.admitted {
                    self.admitted = true;
                    self.admission_epoch = admission_epoch;
                    self.admission_generation = self.admission_generation.saturating_add(1);
                    self.status = "Eva connected — awaiting residence".into();
                }
            }
            Reply::WithdrawalReady {
                connection_nonce,
                host_id,
                incarnation,
                surface_id,
                intent,
                retired_token,
            } if self.modern_ack_matches(&connection_nonce, &host_id, incarnation, &surface_id)
                && self.retirement_matches(retired_token.as_ref()) =>
            {
                if let Some(withdrawal) = self
                    .withdrawal
                    .as_mut()
                    .filter(|w| w.intent == intent && w.previous_token == retired_token)
                {
                    withdrawal.ready = true;
                }
            }
            Reply::WithdrawalResumed {
                connection_nonce,
                host_id,
                incarnation,
                surface_id,
                intent,
                retired_token,
                admission_epoch,
            } if self.modern_ack_matches(&connection_nonce, &host_id, incarnation, &surface_id)
                && self.retirement_matches(retired_token.as_ref())
                && self.withdrawal.as_ref().is_some_and(|w| {
                    w.intent == intent
                        && w.ready
                        && w.resume_requested
                        && w.resume_sent
                        && w.previous_token == retired_token
                })
                && admission_epoch > self.admission_epoch =>
            {
                self.withdrawal = None;
                self.admitted = true;
                self.admission_epoch = admission_epoch;
                self.activation_sent = false;
                self.drawn = None;
                self.presented = None;
                self.admission_generation = self.admission_generation.saturating_add(1);
                self.status = "Eva connected — window kept open".into();
                if self.reclose_after_resume {
                    self.reclose_after_resume = false;
                    self.begin_withdrawal();
                }
            }
            Reply::WithdrawalAccepted {
                host_id,
                incarnation,
            } => {
                if !self.modern && host_id == self.host.id && incarnation == self.host.incarnation {
                    self.withdrawal_accepted = true;
                }
            }
            Reply::RetirementAccepted { token } => {
                if self.retired.as_ref().is_some_and(|(old, _)| old == &token)
                    && self.retirement_submitted
                {
                    self.retirement_accepted = Some(token);
                }
            }
            Reply::Comfort { quiet, night } => {
                self.quiet = quiet;
                self.night = night;
            }
            Reply::OperationError { operation, reason } => {
                self.operation_error = Some(format!("{operation}: {reason}"));
            }
            Reply::Appearance { skin, motion } => {
                self.skin = skin;
                self.motion = motion;
            }
            Reply::Accepted { boot_id, .. } => {
                if self.modern {
                    self.disconnect();
                    self.status = "Eva server does not support negotiated host admission".into();
                    return None;
                }
                self.withdrawal_accepted = false;
                self.connection_generation = self.connection_generation.saturating_add(1);
                if self.boot.as_ref() != Some(&boot_id) {
                    self.token = None;
                    self.revision = 0;
                }
                self.boot = Some(boot_id);
                self.status = "Eva connected — awaiting residence".into();
            }
            Reply::Rejected { reason } => {
                self.disconnect();
                self.status = format!("Eva unavailable: {reason}");
            }
            Reply::Prepare { epoch } => {
                if self.boot.is_some()
                    && (!self.modern || self.admitted)
                    && self.host.retirement != RetirementCapability::None
                    && (self.retired.is_none() || self.retirement_submitted)
                {
                    return Some(Request::Prepared { epoch });
                }
            }
            Reply::Grant { token, revision } => {
                if self.host.retirement != RetirementCapability::None
                    && (!self.modern
                        || (self.connection_nonce.is_some()
                            && (self.admitted || self.withdrawal.is_some())))
                    && self.matches_host(&token)
                    && self.boot.as_deref() == Some(token.boot_id.as_str())
                    && revision >= self.revision
                    && (self.retired.is_none() || self.retirement_submitted)
                    && self.retired.as_ref().is_none_or(|(old, _)| {
                        old.boot_id != token.boot_id || token.epoch > old.epoch
                    })
                    && self
                        .token
                        .as_ref()
                        .is_none_or(|current| token.epoch >= current.epoch)
                {
                    self.revision = revision;
                    self.withdrawal_accepted = false;
                    self.retired = None;
                    self.retirement_submitted = false;
                    if self.token.as_ref() != Some(&token) {
                        self.work_pose = None;
                        self.pending_work_position = false;
                        if self.work_pose_supported {
                            self.pose = "idle".into();
                        }
                    }
                    self.token = Some(token);
                    self.status = "Eva · waiting".into();
                }
            }
            Reply::Revoke { token } => {
                if self.matches_host(&token)
                    && (self.token.as_ref() == Some(&token)
                        || self.retired.as_ref().is_some_and(|(old, _)| old == &token))
                {
                    if self.retired.as_ref().is_some_and(|(old, _)| old == &token)
                        && self.token.is_none()
                    {
                        // Reliable-stream retries can arrive after a genuine
                        // native frame was requested or submitted. Nothing
                        // could have redrawn this retired token meanwhile.
                        // Keep its exact obligation and original frame bound.
                        return self.next_control();
                    }
                    self.token = None;
                    self.work_pose = None;
                    self.pending_work_position = false;
                    self.drawn = None;
                    self.presented = None;
                    self.retired = Some((token, self.frame));
                    if let Some(withdrawal) = self.withdrawal.as_mut() {
                        withdrawal.previous_token =
                            self.retired.as_ref().map(|(token, _)| token.clone());
                    }
                    self.retirement_submitted = false;
                    self.status = "Eva moving — awaiting cleared frame".into();
                }
            }
            Reply::Snapshot {
                revision,
                token,
                pose,
                work_pose,
                recovery_blocked,
                ..
            } if revision >= self.revision => {
                self.revision = revision;
                let bound = work_pose.as_ref().and_then(|hint| {
                    (self.work_pose_supported
                        && !recovery_blocked
                        && self.token().is_some()
                        && token.as_ref() == self.token()
                        && self.work_context.as_ref() == Some(&hint.context)
                        && hint.context.task_id.is_some()
                        && hint.status.matches_pose(&pose))
                    .then_some(hint.status)
                });
                // Several snapshots can share a residence revision. An
                // in-flight old marker for this exact token and context
                // must not undo a newer observation, including Unknown.
                if let (Some((_, local)), Some(remote)) = (self.local_work, bound) {
                    if local != remote {
                        return self.next_control();
                    }
                }
                self.work_pose = bound;
                self.pending_work_position = false;
                self.pose = if work_pose.is_some() && self.work_pose.is_none() {
                    "idle".into()
                } else {
                    pose
                };
                if token.as_ref() != self.token.as_ref() {
                    self.token = None;
                }
                if recovery_blocked {
                    self.status =
                        "Eva recovery blocked — old surface needs retirement proof".into();
                }
            }
            _ => {}
        }
        self.next_control()
    }
    /// Call ONLY after the native renderer successfully presented the cleared
    /// frame. A tick, message receipt, layout pass, GPU enqueue or heartbeat is
    /// not evidence. The serial must identify a frame begun after revocation.
    pub fn frame_presented(&mut self, serial: u64) -> Option<Request> {
        if self.retired.is_none() {
            let (token, at) = self.drawn.as_ref()?;
            if serial >= *at
                && self.accepts_callback(token)
                && self.presented.as_ref() != Some(token)
            {
                let token = token.clone();
                self.presented = Some(token.clone());
                return Some(Request::Presented { token });
            }
            return None;
        }
        let (token, after) = self.retired.as_ref()?;
        if serial <= *after
            || self.host.retirement == RetirementCapability::None
            || self.retirement_submitted
            || self.boot.is_none()
        {
            return None;
        }
        let token = token.clone();
        self.retirement_submitted = true;
        Some(Request::Retired {
            token,
            presentation_serial: serial,
        })
    }
}

fn requires_reconnect(reply: &Reply) -> bool {
    matches!(reply, Reply::Rejected { .. })
}

// The channel has a fixed 64-event bound; keeping replies inline avoids a heap
// allocation for every event. The rare disconnect marker shares that bounded storage.
#[allow(clippy::large_enum_variant)]
enum WorkerEvent {
    Reply(Reply),
    Disconnected,
}

/// The control data stays in bounded queues. The eventfd only signals work.
struct ControlWake(OwnedFd);

impl ControlWake {
    fn new() -> io::Result<Self> {
        // The returned descriptor is unique, nonblocking, and closed on exec.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    fn notify(&self) {
        let value = 1u64.to_ne_bytes();
        loop {
            // An eventfd that is already full remains readable.
            if unsafe { libc::write(self.0.as_raw_fd(), value.as_ptr().cast(), value.len()) } >= 0
                || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                return;
            }
        }
    }

    fn clear(&self) -> io::Result<()> {
        let mut count = [0u8; 8];
        loop {
            if unsafe { libc::read(self.0.as_raw_fd(), count.as_mut_ptr().cast(), count.len()) }
                >= 0
            {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::WouldBlock => return Ok(()),
                io::ErrorKind::Interrupted => continue,
                _ => return Err(error),
            }
        }
    }
}
const WORKER_QUEUE_CAPACITY: usize = 64;

type PassiveMetadata = Arc<std::sync::Mutex<[Option<Request>; 3]>>;

struct HostWorker<W> {
    control: Arc<ControlWake>,
    requests: mpsc::Receiver<Request>,
    events: mpsc::SyncSender<WorkerEvent>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    metadata: PassiveMetadata,
    host: Host,
    wake: W,
    delegates: bool,
    native_x11_window: Option<u32>,
}

impl<W: Fn()> HostWorker<W> {
    fn stopped(&self) -> bool {
        self.stop.load(std::sync::atomic::Ordering::Acquire)
    }

    fn run(self) {
        let session = std::env::var("XDG_SESSION_ID").unwrap_or_default();
        let path = std::env::var_os("EVA_COMPANION_SOCKET")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default())
                    .join("jcompanion/eva.sock")
            });
        let mut disconnected_notice = false;
        let mut level =
            worker_features(usize::MAX, self.delegates, self.native_x11_window.is_some()).len();
        while !self.stopped() {
            let attempted_level = level;
            if self
                .connected(&path, &session, &mut level, &mut disconnected_notice)
                .is_ok()
            {
                break;
            }
            if level < attempted_level {
                // The daemon explicitly rejected this newer feature prefix.
                // Each retry shortens it, so negotiate without transport backoff.
                continue;
            }
            if !disconnected_notice {
                // If delivery fails, terminate and let the GUI observe channel closure.
                let sent = self.events.try_send(WorkerEvent::Disconnected);
                (self.wake)();
                if sent.is_err() {
                    break;
                }
                disconnected_notice = true;
            }
            for _ in 0..20 {
                if self.stopped() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    fn connected(
        &self,
        path: &std::path::Path,
        session: &str,
        level: &mut usize,
        disconnected_notice: &mut bool,
    ) -> io::Result<()> {
        if self.stopped() {
            return Ok(());
        }
        let features = worker_features(*level, self.delegates, self.native_x11_window.is_some());
        let mut client = companion_client::Client::connect_with_features(
            path,
            session,
            self.host.clone(),
            features,
        )?;
        let mut accepted = false;
        loop {
            // An enqueue after this clear still leaves a signal for the next wait.
            // Check shutdown after clearing so its wake cannot be consumed and lost.
            self.control.clear()?;
            if self.stopped() {
                return Ok(());
            }
            if !client.boot_id().is_empty() {
                self.flush(&mut client)?;
            }
            let replies = client.poll()?;
            if replies.is_empty() {
                client.wait_for_activity(self.control.0.as_fd())?;
                continue;
            }
            let try_older_features = *level > 1 && predates_features(&replies, accepted);
            if self.stopped() {
                return Ok(());
            }
            let accepted_native_window = !accepted && replies.iter().any(|reply| {
                matches!(reply, Reply::HostAccepted { features, .. } if features.contains(&HostFeature::X11LossV1))
            });
            if let Some(window_xid) = self.native_x11_window.filter(|_| accepted_native_window) {
                client.send(Request::X11LossClaim { window_xid })?;
            }
            accepted |= replies
                .iter()
                .any(|reply| matches!(reply, Reply::HostAccepted { .. }));
            let reconnect = replies.iter().any(requires_reconnect);
            for reply in replies {
                self.events
                    .try_send(WorkerEvent::Reply(reply))
                    .map_err(|_| io::Error::other("GUI event queue saturated"))?;
            }
            *disconnected_notice = false;
            (self.wake)();
            if reconnect {
                if try_older_features {
                    *level -= 1;
                }
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "daemon rejected session; reconnect required",
                ));
            }
            // A handshake can unlock queued controls and EOF can follow the
            // final frame. Check both before blocking again.
        }
    }

    fn flush(&self, client: &mut companion_client::Client) -> io::Result<()> {
        self.flush_pending(|request| client.send(request))
    }

    fn flush_pending(&self, mut send: impl FnMut(Request) -> io::Result<()>) -> io::Result<()> {
        if self.stopped() {
            return Ok(());
        }
        let [focus, geometry, input] = self
            .metadata
            .lock()
            .map(|mut latest| std::mem::take(&mut *latest))
            .map_err(|_| io::Error::other("metadata lock poisoned"))?;
        for request in [geometry, focus, input].into_iter().flatten() {
            if self.stopped() {
                return Ok(());
            }
            send(request)?;
        }
        for request in self.requests.try_iter().take(WORKER_QUEUE_CAPACITY) {
            if self.stopped() {
                return Ok(());
            }
            send(request)?;
        }
        Ok(())
    }
}

/// GUI owner; do not create one per split, block, history entry or preview.
pub struct SharedHost {
    pub gate: HostGate,
    tx: mpsc::SyncSender<Request>,
    rx: mpsc::Receiver<WorkerEvent>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    control_wake: Option<Arc<ControlWake>>,
    failed: bool,
    metadata: PassiveMetadata,
    dialogue: std::collections::VecDeque<Reply>,
    memory: std::collections::VecDeque<Reply>,
    context_access: std::collections::VecDeque<Reply>,
    plans: plan_messages::PlanMessages,
    conversation: Option<Reply>,
    conversation_transfer: Option<Reply>,
    proactivity: Option<(ContextRef, Option<ProactivityView>)>,
    withdrawal_generation: u64,
    /// Read-only history page for this window; see [`history::HistoryView`].
    pub history: history::HistoryView,
    history_context: Option<ContextRef>,
    /// Outcome of explicit voice-text requests; see [`voice_text::VoiceTextStatus`].
    pub voice_text: voice_text::VoiceTextStatus,
    /// Proactive notices for this window's context; see [`notice::NoticeBoard`].
    pub notices: notice::NoticeBoard,
    /// Eva's reviewable proposals and active goals; see [`proposal::ProposalBoard`].
    pub proposals: proposal::ProposalBoard,
    /// Agent handoffs into this window's task composer; see [`handoff::HandoffBoard`].
    pub handoffs: handoff::HandoffBoard,
    pub provider_card: work_card::ProviderCard,
    owner_diagnostics: owner_diagnostics::Diagnostics,
    #[cfg(target_os = "linux")]
    wayland_challenge: Option<WaylandChallenge>,
    handoff_generation: u64,
}

#[cfg(target_os = "linux")]
struct WaylandChallenge {
    challenge: String,
    expires_at_ns: u64,
    token: Token,
}
const FEATURES: [HostFeature; 12] = [
    HostFeature::WithdrawalResumeV1,
    HostFeature::DialogueHistoryV1,
    HostFeature::VoiceTextV1,
    HostFeature::CognitionNoticeV1,
    HostFeature::CognitionProposalV1,
    HostFeature::CognitionDelegationV1,
    HostFeature::ConversationContextV1,
    HostFeature::DialogueProgressV1,
    HostFeature::ConversationTransferV1,
    HostFeature::ProviderControlsV1,
    HostFeature::ProactivityControlsV1,
    HostFeature::ConversationSourcesV1,
];
const COMMON_EXTENSIONS: &[HostFeature] = &[
    HostFeature::MemoryManagementMetadataV1,
    HostFeature::OwnerDiagnosticsV1,
    #[cfg(target_os = "linux")]
    HostFeature::WaylandOwnerLocationV1,
    HostFeature::MemoryConfidenceV1,
    HostFeature::WorkspaceContextV1,
    HostFeature::MemoryTypedV1,
];
/// The first `level` features a modern host asks for. An older coordinator
/// rejects a longer list as a schema error before admission; the worker then
/// retries one level shorter and the missing features stay unavailable.
fn worker_features(level: usize, delegates: bool, native_x11: bool) -> Vec<HostFeature> {
    FEATURES
        .iter()
        .copied()
        .filter(|feature| delegates || *feature != HostFeature::CognitionDelegationV1)
        .chain(native_x11.then_some(HostFeature::X11LossV1))
        .chain(COMMON_EXTENSIONS.iter().copied())
        .chain(delegates.then_some(HostFeature::PlanRepairV1))
        .chain(std::iter::once(HostFeature::ConversationCompactionV1))
        .chain(delegates.then_some(HostFeature::AgentTaskProgressV1))
        .chain(std::iter::once(HostFeature::ProjectNoticesV1))
        .chain(std::iter::once(HostFeature::TerminalHostNoticesV1))
        .chain(delegates.then_some(HostFeature::PlanValidationNoticesV1))
        .chain(delegates.then_some(HostFeature::RetainedPlanReportsV1))
        .chain(delegates.then_some(HostFeature::PlanReportRetentionV1))
        .chain(delegates.then_some(HostFeature::PlanReportReleaseV1))
        .chain(delegates.then_some(HostFeature::PlanRecoveryV1))
        .chain(delegates.then_some(HostFeature::PlanReportRecoveryV1))
        .chain(std::iter::once(HostFeature::TransferredDialogueHistoryV1))
        .chain(delegates.then_some(HostFeature::PlanNodePreparationV1))
        .chain(delegates.then_some(HostFeature::PlanPreparedGoalEvidenceV1))
        .chain(delegates.then_some(HostFeature::PlanRepairEvidenceV1))
        .chain(delegates.then_some(HostFeature::PlanReportProcedureV1))
        .chain(std::iter::once(HostFeature::WorkPoseV1))
        .chain(std::iter::once(HostFeature::LocalCalmIdleV1))
        .take(level.max(1))
        .collect()
}
fn predates_features(replies: &[Reply], accepted: bool) -> bool {
    !accepted
        && replies.iter().any(|reply| {
            matches!(reply, Reply::Rejected { reason }
                if reason == "invalid_schema" || reason == "invalid_host_features")
        })
}

/// Resolves one opted-in host startup when its frontend can identify the
/// actual mapped native drawing window. `None` starts an ordinary host.
/// Dropping an unresolved startup cancels it without opening a connection.
pub struct NativeX11Startup(mpsc::SyncSender<Option<u32>>);

impl NativeX11Startup {
    pub fn resolve(self, mapped_window: Option<u32>) -> bool {
        self.0
            .try_send(mapped_window.filter(|xid| *xid != 0))
            .is_ok()
    }
}

enum NativeX11Window {
    Resolved(Option<u32>),
    Pending(mpsc::Receiver<Option<u32>>),
}

impl NativeX11Window {
    fn wait(self, stop: &std::sync::atomic::AtomicBool) -> Result<Option<u32>, ()> {
        let receiver = match self {
            Self::Resolved(window) => return Ok(window),
            Self::Pending(receiver) => receiver,
        };
        loop {
            if stop.load(std::sync::atomic::Ordering::Acquire) {
                return Err(());
            }
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(window) => return Ok(window),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(()),
            }
        }
    }
}

impl SharedHost {
    /// A host without an agent task composer: negotiates everything except
    /// `CognitionDelegationV1`, so it never receives handoffs.
    pub fn from_env(
        app: &str,
        capability: RetirementCapability,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::from_env_with(
            app,
            capability,
            wake,
            false,
            NativeX11Window::Resolved(None),
        )
    }
    /// A host that can open its own task composer for an approved handoff.
    pub fn from_env_delegating(
        app: &str,
        capability: RetirementCapability,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::from_env_with(app, capability, wake, true, NativeX11Window::Resolved(None))
    }
    /// Opt in using only the pinned, native drawing window of this host.
    pub fn from_env_delegating_with_x11(
        app: &str,
        capability: RetirementCapability,
        native_x11_window: Option<u32>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::from_env_with(
            app,
            capability,
            wake,
            true,
            NativeX11Window::Resolved(native_x11_window.filter(|xid| *xid != 0)),
        )
    }
    /// Opted-in frontends that start hidden may wait for native mapping before
    /// negotiating X11 loss. Only the worker waits; the GUI remains responsive.
    pub fn from_env_delegating_pending_x11(
        app: &str,
        capability: RetirementCapability,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> (Self, NativeX11Startup) {
        let (sender, receiver) = mpsc::sync_channel(1);
        let host = Self::from_env_with(
            app,
            capability,
            wake,
            true,
            NativeX11Window::Pending(receiver),
        );
        (host, NativeX11Startup(sender))
    }
    fn from_env_with(
        app: &str,
        capability: RetirementCapability,
        wake: impl Fn() + Send + Sync + 'static,
        delegates: bool,
        native_x11_window: NativeX11Window,
    ) -> Self {
        let host = Host {
            id: format!("{app}-{}", uuid::Uuid::new_v4()),
            incarnation: 1,
            surface_id: "eva-overlay".into(),
            retirement: capability,
        };
        let (tx, requests) = mpsc::sync_channel(WORKER_QUEUE_CAPACITY);
        let (events, rx) = mpsc::sync_channel(WORKER_QUEUE_CAPACITY);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let control_wake = ControlWake::new().ok().map(Arc::new);
        let metadata = Arc::new(std::sync::Mutex::new([None, None, None]));
        let spawned = control_wake.as_ref().cloned().is_some_and(|control| {
            let mut worker = HostWorker {
                control,
                requests,
                events,
                stop: stop.clone(),
                metadata: metadata.clone(),
                host: host.clone(),
                wake,
                delegates,
                native_x11_window: None,
            };
            std::thread::Builder::new()
                .name(format!("{app}-eva-ipc"))
                .spawn(move || {
                    if let Ok(window) = native_x11_window.wait(&worker.stop) {
                        worker.native_x11_window = window;
                        worker.run();
                    }
                })
                .is_ok()
        });
        Self {
            gate: HostGate::new_modern(host),
            tx,
            rx,
            stop,
            control_wake,
            failed: !spawned,
            metadata,
            dialogue: Default::default(),
            memory: Default::default(),
            context_access: Default::default(),
            plans: Default::default(),
            conversation: None,
            conversation_transfer: None,
            proactivity: None,
            withdrawal_generation: 0,
            history: Default::default(),
            history_context: None,
            voice_text: Default::default(),
            notices: Default::default(),
            proposals: Default::default(),
            handoffs: Default::default(),
            provider_card: Default::default(),
            owner_diagnostics: Default::default(),
            #[cfg(target_os = "linux")]
            wayland_challenge: None,
            handoff_generation: 0,
        }
    }
    /// The next approved handoff to open in this window's task composer.
    pub fn take_handoff(&mut self) -> Option<AgentHandoff> {
        self.handoffs.take()
    }
    fn send_handoff(&mut self, request: Option<Request>) {
        if let Some(request) = request.filter(|_| self.gate.delegation_supported) {
            self.send(request);
        }
    }
    pub fn handoff_opened(&mut self, operation_id: &str) {
        let r = self.handoffs.opened(operation_id);
        self.send_handoff(r);
    }
    pub fn handoff_closed(&mut self, operation_id: &str) {
        let r = self.handoffs.closed(operation_id);
        self.send_handoff(r);
    }
    pub fn handoff_unavailable(&mut self, operation_id: &str, reason: &str) {
        let r = self.handoffs.unavailable(operation_id, reason);
        self.send_handoff(r);
    }
    pub fn handoff_created(&mut self, operation_id: &str, agent_task_id: &str) {
        let r = self.handoffs.created(operation_id, agent_task_id);
        self.send_handoff(r);
    }
    /// Report a linked task's own lifecycle (no-op when unchanged or unlinked).
    pub fn agent_task_status(
        &mut self,
        agent_task_id: &str,
        state: AgentTaskState,
        validation: AgentValidation,
    ) {
        let r = self.handoffs.status(agent_task_id, state, validation);
        self.send_handoff(r);
    }
    /// Report the live host cursor for a task created from an approved handoff.
    pub fn agent_task_progress(
        &mut self,
        agent_task_id: &str,
        runtime_id: &str,
        epoch: u64,
        sequence: u64,
    ) {
        if !self.gate.agent_task_progress_supported || !self.gate.admits_work_card() {
            return;
        }
        let request = self.handoffs.progress(
            agent_task_id,
            runtime_id,
            epoch,
            sequence,
            std::time::Instant::now(),
        );
        self.send_handoff(request);
    }
    /// The user approved the exact proposal shown.
    pub fn approve_proposal(&mut self, proposal_id: &str) {
        if let Some(request) = self.proposals.approve(proposal_id) {
            self.send(request);
        }
    }
    pub fn decline_proposal(&mut self, proposal_id: &str) {
        if let Some(request) = self.proposals.decline(proposal_id) {
            self.send(request);
        }
    }
    /// Explicit button: watch this context's task until it finishes.
    pub fn watch_task(&mut self, context: &ContextRef) -> Result<(), &'static str> {
        if self.failed || !self.gate.admitted {
            return Err("Eva is not connected.");
        }
        if !self.gate.proposals_supported {
            return Err("Update the Eva coordinator to watch tasks.");
        }
        if context.task_id.is_none() {
            return Err("This pane has no task to watch.");
        }
        self.send(Request::WatchTask {
            context: context.clone(),
        });
        Ok(())
    }
    pub fn cancel_goal(&mut self, goal_id: &str) {
        if self.gate.proposals_supported
            && self.proposals.goals().iter().any(|g| g.goal_id == goal_id)
        {
            self.send(Request::GoalCancel {
                goal_id: goal_id.into(),
            });
        }
    }
    /// Acknowledge a notice the window actually drew (once per notice).
    pub fn notice_displayed(&mut self, notice_id: &str) {
        if let Some(request) = self.notices.displayed(notice_id) {
            self.send(request);
        }
    }
    /// The user closed a notice.
    pub fn dismiss_notice(&mut self, notice_id: &str) {
        if let Some(request) = self.notices.dismiss(notice_id) {
            self.send(request);
        }
    }
    /// Asks Eva, through the coordinator, for its latest retained spoken reply.
    /// A ready review arrives as an ordinary `MemoryReview` for `context`.
    pub fn request_voice_text_review(
        &mut self,
        context: &ContextRef,
        scope: MemoryScope,
    ) -> Result<(), &'static str> {
        if self.failed || !self.gate.admitted {
            return Err("Eva is not connected.");
        }
        if !self.gate.voice_text_supported {
            return Err("Update the Eva coordinator to review spoken replies.");
        }
        let request_id = self.voice_text.begin()?;
        self.send(Request::VoiceTextReview {
            request_id,
            context: context.clone(),
            scope,
        });
        Ok(())
    }
    /// Asks Eva to drop every retained spoken reply now.
    pub fn forget_voice_text(&mut self, context: &ContextRef) -> Result<(), &'static str> {
        if self.failed || !self.gate.admitted {
            return Err("Eva is not connected.");
        }
        if !self.gate.voice_text_supported {
            return Err("Update the Eva coordinator to manage spoken replies.");
        }
        let request_id = self.voice_text.begin()?;
        self.send(Request::VoiceTextForget {
            request_id,
            context: context.clone(),
        });
        Ok(())
    }
    /// Sends one explicit history page request for the window's current,
    /// already registered context.
    pub fn request_history(
        &mut self,
        context: &ContextRef,
        older: bool,
    ) -> Result<(), &'static str> {
        if self.failed || !self.gate.admitted {
            return Err("Eva is not connected. History is unavailable.");
        }
        if !self.gate.history_supported {
            return Err("Update the Eva coordinator to view history.");
        }
        let request = self.history.request(context, older)?;
        self.send(request);
        Ok(())
    }
    pub fn begin_frame(&mut self, serial: u64) {
        self.gate.begin_frame(serial)
    }
    /// Register actual body/compact drawing in this native frame (not a grant).
    pub fn body_submitted(&mut self, serial: u64) {
        self.gate.body_submitted(serial)
    }
    pub fn poll(&mut self) -> bool {
        if self.failed {
            return false;
        }
        let mut changed = false;
        loop {
            match self.rx.try_recv() {
                Ok(WorkerEvent::Reply(mut r)) => {
                    changed = true;
                    if matches!(&r, Reply::HostAccepted { .. }) {
                        self.history.withdraw_transferred_history();
                        self.history_context = None;
                        self.plans.disconnected();
                        self.owner_diagnostics = Default::default();
                        #[cfg(target_os = "linux")]
                        {
                            self.wayland_challenge = None;
                        }
                    }
                    #[cfg(target_os = "linux")]
                    if let Reply::WaylandOwnerRegister {
                        challenge,
                        expires_at_ns,
                    } = r
                    {
                        if self.gate.wayland_owner_supported
                            && self.gate.admits_work_card()
                            && valid_wayland_owner_challenge(&challenge)
                            && wayland_owner::boottime_ns().is_some_and(|now| {
                                now < expires_at_ns
                                    && expires_at_ns.saturating_sub(now) <= 2_000_000_000
                            })
                        {
                            if let Some(token) = self.gate.token().cloned() {
                                self.wayland_challenge = Some(WaylandChallenge {
                                    challenge,
                                    expires_at_ns,
                                    token,
                                });
                            }
                        }
                        continue;
                    }
                    if matches!(
                        &r,
                        Reply::OwnerDiagnostics { .. } | Reply::OwnerLocationResult { .. }
                    ) {
                        if self.gate.owner_diagnostics_supported && self.gate.admits_work_card() {
                            self.owner_diagnostics.observe(r);
                        }
                        continue;
                    }
                    if matches!(r, Reply::DialogueHistoryWithdrawn { .. }) {
                        self.clear_work_card();
                    }
                    if let Reply::ConversationContext {
                        turn_id,
                        used_turn_ids,
                        used_turns,
                        used_compacted_turn_ids,
                        ..
                    } = &mut r
                    {
                        if self.gate.conversation_supported {
                            if !self.gate.conversation_sources_supported
                                || turn_id.is_none()
                                || used_turn_ids.len() != used_turns.len()
                                || !used_turn_ids
                                    .iter()
                                    .zip(used_turns.iter())
                                    .all(|(id, source)| id == &source.turn_id)
                            {
                                used_turns.clear();
                            }
                            if !self.gate.conversation_compaction_supported
                                || turn_id.is_none()
                                || used_compacted_turn_ids.len() > 16
                                || used_compacted_turn_ids
                                    .iter()
                                    .enumerate()
                                    .any(|(index, id)| {
                                        !identifier(id)
                                            || used_compacted_turn_ids[..index].contains(id)
                                            || used_turn_ids.contains(id)
                                    })
                            {
                                used_compacted_turn_ids.clear();
                            }
                            self.conversation = Some(r);
                        }
                        continue;
                    }
                    if let Reply::ConversationTransfer {
                        context, status, ..
                    } = &r
                    {
                        if self.gate.transferred_dialogue_history_supported()
                            && self.gate.admits_work_card()
                            && self.history_context.as_ref() == Some(context)
                        {
                            self.history.observe_transfer(context, status);
                        }
                        if self.gate.conversation_transfer_supported {
                            self.conversation_transfer = Some(r);
                        }
                        continue;
                    }
                    if let Reply::DialogueProgress {
                        turn_id,
                        context,
                        phase,
                    } = r
                    {
                        if !self.gate.dialogue_progress_supported {
                            continue;
                        }
                        let status = match phase {
                            DialoguePhase::WaitingProvider => "waiting_provider",
                            DialoguePhase::UsingTool { name } => match name.as_str() {
                                "get_task_status" => "using_tool_get_task_status",
                                "search_memory" => "using_tool_search_memory",
                                "list_goals" => "using_tool_list_goals",
                                _ => "using_tool",
                            },
                        };
                        // Existing native cards share the dialogue render path.
                        r = Reply::Dialogue {
                            turn_id,
                            context,
                            status: status.into(),
                            reply: None,
                        };
                    }
                    if self.gate.provider_controls_supported && self.provider_card.observe(&r) {
                        continue;
                    }
                    if let Reply::ProactivityState { context, view } = &r {
                        if self.gate.proactivity_supported && self.gate.admits_work_card() {
                            if let Some((_, current)) = self
                                .proactivity
                                .as_mut()
                                .filter(|(expected, _)| expected == context)
                            {
                                *current = Some(view.clone());
                            }
                        }
                        continue;
                    }
                    if self.history.observe(&r) || self.voice_text.observe(&r) {
                        continue;
                    }
                    if matches!(
                        &r,
                        Reply::CognitionNotice { .. }
                            | Reply::CognitionNoticeWithdrawn { .. }
                            | Reply::CognitionNoticeRevoked { .. }
                    ) {
                        if self.gate.notices_supported
                            && (!matches!(&r, Reply::CognitionNoticeRevoked { .. })
                                || self.gate.proactivity_supported)
                            && (!matches!(&r, Reply::CognitionNotice { notice } if notice.task_ref.starts_with("project:"))
                                || self.gate.project_notices_supported)
                            && (!matches!(&r, Reply::CognitionNotice { notice } if notice.task_ref.starts_with("host:"))
                                || self.gate.terminal_host_notices_supported)
                            && (!matches!(&r, Reply::CognitionNotice { notice } if is_plan_validation_notice(notice))
                                || self.gate.plan_validation_notices_supported)
                        {
                            self.notices.observe(&r);
                        }
                        continue;
                    }
                    if plan_messages::PlanMessages::is_reply(&r) {
                        let enabled = self.gate.admits_work_card()
                            && self.gate.proposals_supported
                            && self.gate.delegation_supported
                            && (!matches!(
                                &r,
                                Reply::PlanReportPage { .. }
                                    | Reply::PlanReportCatalogPage { .. }
                                    | Reply::PlanReportResult { .. }
                            ) || self.gate.retained_plan_reports_supported())
                            && (!matches!(
                                &r,
                                Reply::PlanReportRetentionReview { .. }
                                    | Reply::PlanReportChangeResult { .. }
                            ) || self.gate.plan_report_retention_supported())
                            && (!matches!(
                                &r,
                                Reply::PlanReportReleaseReview { .. }
                                    | Reply::PlanReportReleaseResult { .. }
                                    | Reply::RetainedPlanReportReleased { .. }
                            ) || self.gate.plan_report_release_supported())
                            && (!matches!(
                                &r,
                                Reply::PlanRecoveryOffer { .. } | Reply::PlanRecoveryResult { .. }
                            ) || self.gate.plan_recovery_supported())
                            && (!matches!(
                                &r,
                                Reply::PlanReportRecoveryOffer { .. }
                                    | Reply::PlanReportRecoveryResult { .. }
                            ) || self.gate.plan_report_recovery_supported())
                            && (!matches!(&r, Reply::PlanNodePreparationResult { .. })
                                || self.gate.plan_node_preparation_supported());
                        let enabled = enabled
                            && (!matches!(
                                &r,
                                Reply::PlanProofPage {
                                    prepared_goal_checks: Some(_),
                                    ..
                                }
                            ) || self.gate.plan_prepared_goal_evidence_supported());
                        let enabled = enabled
                            && (!matches!(&r, Reply::PlanRepairProofPage { .. })
                                || self.gate.plan_repair_evidence_supported());
                        let selection_reply = matches!(
                            &r,
                            Reply::PlanSelectionResult { .. } | Reply::PlanApprovalResult { .. }
                        )
                        .then(|| r.clone());
                        match self.plans.observe(r, enabled) {
                            Ok(true) => {
                                if let Some(reply) = selection_reply {
                                    self.proposals.observe(&reply);
                                }
                            }
                            Ok(false) => {}
                            Err(()) => {
                                self.gate.disconnect();
                                self.plans.disconnected();
                                self.failed = true;
                                self.stop_worker();
                                return true;
                            }
                        }
                        continue;
                    }
                    if matches!(&r, Reply::AgentHandoff { .. }) {
                        if self.gate.delegation_supported {
                            self.handoffs.observe(&r);
                        }
                        continue;
                    }
                    if matches!(
                        &r,
                        Reply::CognitionProposal { .. }
                            | Reply::CognitionProposalResult { .. }
                            | Reply::Goals { .. }
                    ) {
                        if self.gate.proposals_supported {
                            self.proposals.observe(&r);
                        }
                        continue;
                    }
                    if matches!(
                        &r,
                        Reply::ContextAccessReview { .. }
                            | Reply::WorkspaceContextReview { .. }
                            | Reply::WorkspaceContextProgress { .. }
                    ) {
                        if self.context_access.len() >= 8 {
                            self.gate.disconnect();
                            self.failed = true;
                            self.stop_worker();
                            return true;
                        }
                        self.context_access.push_back(r);
                        continue;
                    }
                    if matches!(&r, Reply::Dialogue { .. }) {
                        if self.dialogue.len() >= 32 {
                            self.gate.disconnect();
                            self.failed = true;
                            self.stop_worker();
                            return true;
                        }
                        self.dialogue.push_back(r);
                        continue;
                    }
                    if let Reply::MemoryReview { review, .. } = &r {
                        if matches!(review.change, MemoryChange::SetConfidence { .. })
                            && (!self.gate.memory_confidence_supported()
                                || !work_card::valid_memory_confidence_review(review))
                        {
                            self.gate.disconnect();
                            self.gate.status =
                                "Invalid memory confidence review; reconnect and review again"
                                    .into();
                            self.failed = true;
                            self.stop_worker();
                            return true;
                        }
                    }
                    if matches!(&r, Reply::MemoryTypedReview { review, .. }
                        if !self.gate.memory_typed_supported()
                            || !matches!(review.change, MemoryChange::Put { .. }))
                    {
                        self.gate.disconnect();
                        self.gate.status =
                            "Invalid typed memory review; reconnect and review again".into();
                        self.failed = true;
                        self.stop_worker();
                        return true;
                    }
                    if matches!(&r, Reply::MemoryListWithMetadata { .. })
                        && !self.gate.memory_management_metadata_supported
                    {
                        continue;
                    }
                    if matches!(
                        &r,
                        Reply::MemoryList { .. }
                            | Reply::MemoryListWithMetadata { .. }
                            | Reply::MemoryReview { .. }
                            | Reply::MemoryTypedReview { .. }
                            | Reply::MemoryResult { .. }
                            | Reply::MemoryScopeReview { .. }
                            | Reply::TaskScopes { .. }
                            | Reply::MemoryScopes { .. }
                    ) {
                        if self.memory.len() >= 32 {
                            self.gate.disconnect();
                            self.failed = true;
                            self.stop_worker();
                            return true;
                        }
                        self.memory.push_back(r);
                        continue;
                    }
                    if let Some(r) = self.gate.receive(r) {
                        self.send(r);
                        if self.failed {
                            return true;
                        }
                    }
                }
                Ok(WorkerEvent::Disconnected) => {
                    self.gate.disconnect();
                    self.history.disconnected();
                    self.plans.disconnected();
                    self.clear_work_card();
                    changed = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.gate.disconnect();
                    self.history.disconnected();
                    self.plans.disconnected();
                    self.clear_work_card();
                    self.failed = true;
                    return true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        if !self.gate.provider_controls_supported || self.failed {
            self.provider_card.disconnect();
        }
        if !self.gate.admits_work_card() || self.failed {
            self.history.hide_transferred_history();
            self.plans.withdrawn();
            self.owner_diagnostics.dismiss();
        }
        if !self.gate.history_supported || self.failed {
            // Every disconnect path, including bounded-queue failures.
            self.history.disconnected();
        }
        if !self.gate.voice_text_supported || self.failed {
            self.voice_text.disconnected();
        }
        if !self.gate.notices_supported || self.failed {
            self.notices.disconnected();
        }
        if !self.gate.proposals_supported || self.failed {
            self.proposals.disconnected();
        }
        if !self.gate.delegation_supported || self.failed {
            self.handoffs.disconnected();
        } else if self.gate.admitted && self.gate.admission_generation() != self.handoff_generation
        {
            // A fresh admission may follow a coordinator restart: resend what
            // the task runtime last reported for every created task.
            self.handoff_generation = self.gate.admission_generation();
            for request in self.handoffs.reconnected() {
                self.send(request);
            }
        }
        self.flush_controls();
        changed
    }
    fn clear_work_card(&mut self) {
        self.history.hide_transferred_history();
        if !self.gate.history_supported || self.failed {
            self.history_context = None;
        }
        self.withdrawal_generation = self.withdrawal_generation.wrapping_add(1);
        self.conversation = None;
        self.conversation_transfer = None;
        self.proactivity = None;
        self.dialogue.clear();
        self.context_access.clear();
        self.memory.clear();
        self.plans.withdrawn();
        self.owner_diagnostics.dismiss();
        #[cfg(target_os = "linux")]
        {
            self.wayland_challenge = None;
        }
    }

    #[cfg(target_os = "linux")]
    fn current_wayland_challenge(&mut self) -> Option<&WaylandChallenge> {
        if self.wayland_challenge.as_ref().is_some_and(|claim| {
            self.failed
                || !self.gate.admits_work_card()
                || !self.gate.wayland_owner_supported
                || self.gate.token() != Some(&claim.token)
                || wayland_owner::boottime_ns().is_none_or(|now| now >= claim.expires_at_ns)
        }) {
            self.wayland_challenge = None;
        }
        self.wayland_challenge.as_ref()
    }

    #[cfg(target_os = "linux")]
    pub fn wayland_owner_challenge(&mut self) -> Option<&str> {
        self.current_wayland_challenge()
            .map(|claim| claim.challenge.as_str())
    }

    #[cfg(target_os = "linux")]
    pub fn wayland_owner_challenge_deadline_ns(&mut self) -> Option<u64> {
        self.current_wayland_challenge()
            .map(|claim| claim.expires_at_ns)
    }

    #[cfg(target_os = "linux")]
    pub fn wayland_owner_registration_sent(&mut self, challenge: &str) {
        if self
            .wayland_challenge
            .as_ref()
            .is_some_and(|claim| claim.challenge == challenge)
        {
            self.wayland_challenge = None;
        }
    }

    pub fn owner_diagnostics(&self) -> Option<&owner_diagnostics::View> {
        if self.failed || !self.gate.owner_diagnostics_supported || !self.gate.admits_work_card() {
            return None;
        }
        self.owner_diagnostics.view()
    }

    pub fn locate_previous_owner(&mut self) -> Result<(), &'static str> {
        if self.owner_diagnostics().is_none() {
            return Err("Eva's previous window is unavailable.");
        }
        let request = self.owner_diagnostics.locate()?;
        self.send(request);
        if self.failed {
            return Err("Eva is not connected.");
        }
        Ok(())
    }
    pub fn inspect_provider(&mut self) {
        if self.gate.admits_work_card() && self.gate.provider_controls_supported {
            self.send(Request::ProviderInspect {});
        }
    }
    pub fn set_cloud_mode(&mut self, mode: provider::CloudMode) -> Result<(), &'static str> {
        if !self.gate.admits_work_card() || !self.gate.provider_controls_supported {
            return Err("Provider settings are unavailable.");
        }
        self.send(Request::ProviderSetMode { mode });
        Ok(())
    }
    pub fn proactivity(&self, context: &ContextRef) -> Option<&ProactivityView> {
        if !self.gate.proactivity_supported || !self.gate.admits_work_card() {
            return None;
        }
        self.proactivity
            .as_ref()
            .filter(|(current, _)| current == context)?
            .1
            .as_ref()
    }

    pub fn control_proactivity(
        &mut self,
        context: &ContextRef,
        action: ProactivityAction,
    ) -> Result<(), &'static str> {
        if self.failed || !self.gate.proactivity_supported || !self.gate.admits_work_card() {
            return Err("Temporary suggestion controls are unavailable.");
        }
        if self
            .proactivity
            .as_ref()
            .is_none_or(|(current, _)| current != context)
        {
            return Err("The task or window context changed.");
        }
        self.send(Request::ProactivityControl {
            context: context.clone(),
            action,
        });
        Ok(())
    }
    pub fn check_provider(
        &mut self,
        role: provider::ModelRole,
        live: bool,
    ) -> Result<(), &'static str> {
        if !self.gate.admits_work_card() || !self.gate.provider_controls_supported {
            return Err("Connection checks are unavailable.");
        }
        self.send(Request::ProviderCheck { role, live });
        Ok(())
    }
    pub fn work_card_withdrawal_generation(&self) -> u64 {
        self.withdrawal_generation
    }
    pub fn take_conversation(&mut self) -> Option<Reply> {
        self.conversation.take()
    }
    pub fn take_conversation_transfer(&mut self) -> Option<Reply> {
        self.conversation_transfer.take()
    }
    pub fn take_context_access(&mut self) -> Option<Reply> {
        self.context_access.pop_front()
    }
    pub fn take_dialogue(&mut self) -> Option<Reply> {
        self.dialogue.pop_front()
    }
    /// The next plan response for this exact work-card context. PlanResult
    /// retains its legacy shape; request tags exclude late results on a switch.
    pub fn take_plan(&mut self) -> Option<Reply> {
        if !self.gate.admits_work_card()
            || !self.gate.proposals_supported
            || !self.gate.delegation_supported
        {
            self.plans.withdrawn();
            return None;
        }
        self.plans.take()
    }
    pub fn take_memory(&mut self) -> Option<Reply> {
        self.memory.pop_front()
    }
    pub fn send(&mut self, request: Request) {
        if self.failed
            || (matches!(request, Request::PlanPrepareNode { .. })
                && !self.gate.plan_node_preparation_supported())
            || (matches!(
                request,
                Request::PlanReportRecoveryExport { .. }
                    | Request::PlanReportRecoveryCancel { .. }
                    | Request::PlanReportRecoveryClaim { .. }
            ) && !self.gate.plan_report_recovery_supported())
            || (matches!(
                request,
                Request::PlanRecoveryExport { .. }
                    | Request::PlanRecoveryCancel { .. }
                    | Request::PlanRecoveryClaim { .. }
            ) && !self.gate.plan_recovery_supported())
            || (matches!(
                request,
                Request::PlanReportReleasePreview { .. } | Request::PlanReportRelease { .. }
            ) && !self.gate.plan_report_release_supported())
            || (matches!(
                request,
                Request::PlanReportSeal { .. }
                    | Request::PlanReportRetentionPreview { .. }
                    | Request::PlanRetireRetainingReport { .. }
            ) && !self.gate.plan_report_retention_supported())
            || (matches!(
                request,
                Request::PlanReportCatalog { .. } | Request::PlanReportRead { .. }
            ) && !self.gate.retained_plan_reports_supported())
            || (matches!(request, Request::PlanReportProcedureReview { .. })
                && !self.gate.plan_report_procedure_supported())
            || (matches!(
                request,
                Request::PlanRepairProofRead { .. } | Request::PlanRepairProposeReviewed { .. }
            ) && !self.gate.plan_repair_evidence_supported())
            || (matches!(request, Request::AgentTaskProgress { .. })
                && !self.gate.agent_task_progress_supported())
            || (matches!(request, Request::MemoryProposeTyped { .. })
                && !self.gate.memory_typed_supported())
        {
            return;
        }
        if matches!(&request, Request::PlanRepairPropose { .. })
            && !self.gate.plan_repair_supported()
        {
            return;
        }
        if self.gate.transferred_dialogue_history_supported() && self.gate.admits_work_card() {
            match &request {
                Request::ConversationTransferImport { context, .. }
                    if self.history_context.as_ref() == Some(context) =>
                {
                    self.history.begin_transfer_import(context);
                }
                Request::ConversationControl {
                    context,
                    action:
                        companion_protocol::ConversationAction::New
                        | companion_protocol::ConversationAction::Clear,
                } if self.history_context.as_ref() == Some(context) => {
                    self.history.reset_transferred_context(context);
                }
                _ => {}
            }
        }
        if self.plans.request(&request).is_err() {
            self.gate.disconnect();
            self.plans.disconnected();
            self.failed = true;
            self.stop_worker();
            return;
        }
        if !self.gate.modern {
            self.send_control(request);
            return;
        }
        if let Request::TaskObservation {
            task_id,
            context_revision,
            status,
        } = &request
        {
            self.gate
                .observe_local_work(task_id, *context_revision, *status);
        }
        match request {
            Request::Withdraw => {
                self.history.withdraw_transferred_history();
                self.history_context = None;
                self.plans.withdrawn();
                self.gate.begin_withdrawal();
                self.flush_controls();
            }
            Request::Focus { focused } => self.send_metadata(HostMetadata::Focus { focused }),
            Request::Input { active, selecting } => {
                self.send_metadata(HostMetadata::Input { active, selecting })
            }
            Request::Geometry {
                revision,
                viewport,
                candidates,
                exclusions,
            } => self.send_metadata(HostMetadata::Geometry {
                revision,
                viewport,
                candidates,
                exclusions,
            }),
            Request::ContextObserved { context } => {
                if self.gate.admits_work_card()
                    && context.host_id == self.gate.host_id()
                    && companion_protocol::valid_context(&context)
                {
                    if self.gate.work_pose_supported {
                        self.gate.bind_work_context(Some(&context));
                    }
                    self.history.context_changed(Some(&context));
                    self.history_context = Some(context.clone());
                } else {
                    self.gate.bind_work_context(None);
                    self.history.withdraw_transferred_history();
                    self.history_context = None;
                }
                self.plans.context_changed(&context);
                self.notices.context_changed(&context);
                self.proposals.context_changed(&context);
                if self.gate.proactivity_supported
                    && self.gate.admits_work_card()
                    && self
                        .proactivity
                        .as_ref()
                        .is_none_or(|(current, _)| current != &context)
                {
                    self.proactivity = Some((context.clone(), None));
                }
                self.send_metadata(HostMetadata::ContextObserved { context })
            }
            request => self.send_control(request),
        }
    }
    fn send_metadata(&mut self, metadata: HostMetadata) {
        if !self.gate.admitted || self.gate.withdrawal.is_some() {
            return;
        }
        let Some(connection_nonce) = self.gate.connection_nonce.clone() else {
            return;
        };
        self.send_control(Request::HostMetadata {
            connection_nonce,
            admission_epoch: self.gate.admission_epoch,
            metadata,
        });
    }
    fn send_control(&mut self, request: Request) {
        let slot = match &request {
            Request::Focus { .. }
            | Request::HostMetadata {
                metadata: HostMetadata::Focus { .. },
                ..
            } => Some(0),
            Request::Geometry { .. }
            | Request::HostMetadata {
                metadata: HostMetadata::Geometry { .. },
                ..
            } => Some(1),
            Request::Input { .. }
            | Request::HostMetadata {
                metadata: HostMetadata::Input { .. },
                ..
            } => Some(2),
            _ => None,
        };
        if let Some(slot) = slot {
            if let Ok(mut latest) = self.metadata.lock() {
                latest[slot] = Some(request);
                self.notify_worker();
                return;
            }
        }
        if self.tx.try_send(request).is_err() {
            self.gate.disconnect();
            self.failed = true;
            self.stop_worker();
        } else {
            self.notify_worker();
        }
    }
    fn notify_worker(&self) {
        if let Some(wake) = &self.control_wake {
            wake.notify();
        }
    }
    fn stop_worker(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.notify_worker();
    }
    fn fail_terminal(&mut self) -> bool {
        if self.failed {
            return false;
        }
        self.failed = true;
        self.stop_worker();
        self.gate.disconnect();
        self.history.disconnected();
        self.voice_text.disconnected();
        self.notices.disconnected();
        self.proposals.disconnected();
        self.handoffs.disconnected();
        self.plans.disconnected();
        self.provider_card.disconnect();
        self.clear_work_card();
        if let Ok(mut metadata) = self.metadata.lock() {
            *metadata = [None, None, None];
        }
        true
    }
    /// Permanently stop a host whose pinned native drawing surface was lost.
    /// The old body fence remains unresolved: this does not acknowledge a
    /// retirement, replace the native XID, or permit a later re-admission.
    pub fn abandon_native_surface(&mut self) -> bool {
        self.fail_terminal()
    }
    pub fn frame_presented(&mut self, serial: u64) {
        if let Some(request) = self.gate.frame_presented(serial) {
            self.send(request)
        }
        self.flush_controls();
    }
    fn flush_controls(&mut self) {
        while !self.failed {
            let Some(request) = self.gate.next_control() else {
                break;
            };
            self.send(request);
        }
    }
    /// Cancel GUI exit now; the original clearance continues until exact
    /// retirement is accepted, followed by the explicit resume acknowledgement.
    pub fn cancel_withdrawal(&mut self) {
        if self.failed {
            return;
        }
        self.gate.cancel_withdrawal();
        self.flush_controls();
    }
}
impl Drop for SharedHost {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn gate() -> HostGate {
        HostGate::new(Host {
            id: "h".into(),
            incarnation: 1,
            surface_id: "s".into(),
            retirement: RetirementCapability::NativePresented,
        })
    }
    fn token() -> Token {
        Token {
            companion_id: "eva".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "s".into(),
            boot_id: "b".into(),
            epoch: 1,
        }
    }
    fn active() -> HostGate {
        let mut g = gate();
        g.receive(Reply::Accepted {
            boot_id: "b".into(),
            companion_id: "eva".into(),
            session_id: "s".into(),
        });
        g.receive(Reply::Grant {
            token: token(),
            revision: 1,
        });
        g
    }
    #[test]
    fn revoked_pixels_need_later_real_frame() {
        let mut g = active();
        g.begin_frame(5);
        g.receive(Reply::Revoke { token: token() });
        assert!(g.token().is_none());
        assert!(g.frame_presented(5).is_none());
        assert!(matches!(
            g.frame_presented(6),
            Some(Request::Retired { .. })
        ));
        assert!(g.frame_presented(7).is_none());
    }
    #[test]
    fn disconnect_never_falls_back() {
        let mut g = active();
        g.disconnect();
        assert!(g.token().is_none());
        assert!(!g.accepts_callback(&token()));
        assert!(g.retired.is_some());
    }
    #[test]
    fn stale_callbacks_and_grants_rejected() {
        let mut g = active();
        let mut t = token();
        t.boot_id = "old".into();
        g.receive(Reply::Grant {
            token: t.clone(),
            revision: 9,
        });
        assert!(!g.accepts_callback(&t));
        assert_eq!(g.token(), Some(&token()));
    }
    #[test]
    fn no_presentation_capability_never_proves_retirement() {
        let mut g = active();
        g.host.retirement = RetirementCapability::None;
        g.receive(Reply::Revoke { token: token() });
        assert!(g.frame_presented(999).is_none());
    }
    #[test]
    fn reconnect_retires_old_boot_without_reviving_body() {
        let mut g = active();
        g.begin_frame(4);
        g.disconnect();
        assert!(g.frame_presented(5).is_none());
        g.receive(Reply::Accepted {
            boot_id: "new-boot".into(),
            companion_id: "eva".into(),
            session_id: "s".into(),
        });
        g.receive(Reply::Revoke { token: token() });
        assert!(!g.accepts_callback(&token()));
        assert!(
            matches!(g.frame_presented(6),Some(Request::Retired{token:Token{boot_id,..},..}) if boot_id=="b")
        );
    }
    #[test]
    fn completed_retirement_allows_later_prepare_not_old_callbacks() {
        let mut g = active();
        g.receive(Reply::Revoke { token: token() });
        g.frame_presented(1).unwrap();
        assert!(matches!(
            g.receive(Reply::Prepare { epoch: 2 }),
            Some(Request::Prepared { epoch: 2 })
        ));
        assert!(!g.accepts_callback(&token()));
    }
    #[test]
    fn wrong_incarnation_and_surface_do_not_grant() {
        for wrong in ["incarnation", "surface"] {
            let mut g = active();
            let mut t = token();
            if wrong == "incarnation" {
                t.incarnation += 1;
            } else {
                t.surface_id = "other".into();
            }
            g.receive(Reply::Grant {
                token: t.clone(),
                revision: 99,
            });
            assert!(!g.accepts_callback(&t));
        }
    }
    #[test]
    fn grant_receipt_is_not_actual_presentation() {
        let mut g = active();
        assert!(g.body_presentation_pending());
        assert!(g.frame_presented(1).is_none());
        g.body_submitted(2);
        assert!(g.body_presentation_pending());
        assert!(g.frame_presented(1).is_none());
        assert!(matches!(
            g.frame_presented(2),
            Some(Request::Presented { .. })
        ));
        assert!(g.frame_presented(3).is_none());
        assert!(!g.body_presentation_pending());
        g.begin_frame(4);
        g.receive(Reply::Revoke { token: token() });
        assert!(!g.body_presentation_pending());
        assert!(g.frame_presented(5).is_some());
        let mut next = token();
        next.epoch = 2;
        g.receive(Reply::Grant {
            token: next,
            revision: 2,
        });
        assert!(g.body_presentation_pending());
    }
    #[test]
    fn duplicate_old_grant_cannot_resurrect_retired_body() {
        let mut g = active();
        g.receive(Reply::Revoke { token: token() });
        g.frame_presented(1).unwrap();
        g.receive(Reply::Grant {
            token: token(),
            revision: 1,
        });
        assert!(g.token().is_none());
        let mut fresh = token();
        fresh.epoch = 2;
        g.receive(Reply::Grant {
            token: fresh.clone(),
            revision: 2,
        });
        assert_eq!(g.token(), Some(&fresh));
    }
    #[test]
    fn rejection_reconnects_and_preserves_retirement_obligation() {
        let mut g = active();
        g.begin_frame(7);
        let rejected = Reply::Rejected {
            reason: "session_binding".into(),
        };
        assert!(requires_reconnect(&rejected));
        g.receive(rejected);
        assert!(g.token().is_none());
        assert!(g.receive(Reply::Prepare { epoch: 2 }).is_none());
        assert!(g.frame_presented(8).is_none());
        g.receive(Reply::Accepted {
            boot_id: "b".into(),
            companion_id: "eva".into(),
            session_id: "s".into(),
        });
        g.receive(Reply::Revoke { token: token() });
        assert!(matches!(
            g.frame_presented(9),
            Some(Request::Retired { .. })
        ));
    }
    #[test]
    fn operation_error_does_not_disconnect_or_hide_body() {
        let mut g = active();
        let error = Reply::OperationError {
            operation: "recall".into(),
            reason: "handoff_pending".into(),
        };
        assert!(!requires_reconnect(&error));
        g.receive(error);
        assert!(g.accepts_callback(&token()));
        assert!(g.operation_error().unwrap().contains("handoff_pending"));
    }
    #[test]
    fn metadata_coalesces_without_dropping_ordered_controls() {
        let (tx, requests) = mpsc::sync_channel(64);
        let (_events, rx) = mpsc::sync_channel(64);
        let mut h = SharedHost {
            gate: active(),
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
            proactivity: None,
            withdrawal_generation: 0,
            history: Default::default(),
            history_context: None,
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
        for n in 0..1000 {
            h.send(Request::Focus {
                focused: n % 2 == 0,
            });
            h.send(Request::Input {
                active: n % 2 == 0,
                selecting: false,
            });
        }
        h.send(Request::Recall);
        h.send(Request::Presence {
            mode: Presence::Hidden,
        });
        assert!(!h.failed);
        assert!(matches!(requests.try_recv(), Ok(Request::Recall)));
        assert!(matches!(
            requests.try_recv(),
            Ok(Request::Presence {
                mode: Presence::Hidden
            })
        ));
        assert!(matches!(
            h.metadata.lock().unwrap()[0],
            Some(Request::Focus { focused: false })
        ));
    }
    #[test]
    fn plan_replies_use_the_common_host_queue_and_reset_with_work_card_scope() {
        let (tx, _requests) = mpsc::sync_channel(64);
        let (events, rx) = mpsc::sync_channel(64);
        let mut h = SharedHost {
            gate: active(),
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
            proactivity: None,
            withdrawal_generation: 0,
            history: Default::default(),
            history_context: None,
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
        h.gate.modern = true;
        h.gate.admitted = true;
        h.gate.connection_nonce = Some("nonce".into());
        h.gate.proposals_supported = true;
        h.gate.delegation_supported = true;
        let context = ContextRef {
            host_id: "h".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("alpha".into()),
            revision: 7,
        };
        h.send(Request::ContextObserved {
            context: context.clone(),
        });
        h.send(Request::PlanCatalog {
            context: context.clone(),
        });
        let catalog = Reply::PlanCatalog {
            context: context.clone(),
            plans: vec![],
        };
        events.send(WorkerEvent::Reply(catalog.clone())).unwrap();
        h.poll();
        assert_eq!(h.take_plan(), Some(catalog));
        h.send(Request::PlanCreate {
            context: context.clone(),
            plan_json: "{}".into(),
        });
        let mut other = context.clone();
        other.project_id = Some("beta".into());
        other.revision += 1;
        h.send(Request::ContextObserved {
            context: other.clone(),
        });
        h.send(Request::PlanCreate {
            context: other.clone(),
            plan_json: "{}".into(),
        });
        events
            .send(WorkerEvent::Reply(Reply::PlanResult {
                plan_id: Some("plan-old".into()),
                status: "plan_saved".into(),
            }))
            .unwrap();
        let fresh = Reply::PlanResult {
            plan_id: Some("plan-new".into()),
            status: "plan_saved".into(),
        };
        events.send(WorkerEvent::Reply(fresh.clone())).unwrap();
        h.poll();
        assert_eq!(h.take_plan(), Some(fresh));
        assert!(h.take_plan().is_none());
        h.send(Request::PlanCatalog {
            context: other.clone(),
        });
        events
            .send(WorkerEvent::Reply(Reply::PlanCatalog {
                context: other,
                plans: vec![],
            }))
            .unwrap();
        h.send(Request::Withdraw);
        h.poll();
        assert!(h.take_plan().is_none());
    }

    #[test]
    fn persisted_scope_discovery_is_bounded_and_preserves_review_origin() {
        let (tx, _requests) = mpsc::sync_channel(64);
        let (events, rx) = mpsc::sync_channel(64);
        let mut h = SharedHost {
            gate: active(),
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
            proactivity: None,
            withdrawal_generation: 0,
            history: Default::default(),
            history_context: None,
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
        let discovery = Reply::MemoryScopes {
            scopes: vec![MemoryScope::Project("project-without-task".into())],
            next_after: Some("opaque-cursor".into()),
        };
        let review = Reply::MemoryScopeReview {
            context: ContextRef {
                host_id: "h".into(),
                pane_id: "original-pane".into(),
                task_id: None,
                project_id: Some("project-without-task".into()),
                revision: 7,
            },
            scope: MemoryScope::Project("project-without-task".into()),
            review_id: "review".into(),
            digest: "exact-digest".into(),
        };
        events.send(WorkerEvent::Reply(discovery.clone())).unwrap();
        events.send(WorkerEvent::Reply(review.clone())).unwrap();
        assert!(h.poll());
        assert_eq!(h.take_memory(), Some(discovery.clone()));
        assert_eq!(h.take_memory(), Some(review));
        assert!(h.take_memory().is_none());
        assert!(h.gate.accepts_callback(&token()));
        for _ in 0..33 {
            events.send(WorkerEvent::Reply(discovery.clone())).unwrap();
        }
        h.poll();
        assert!(h.failed);
        assert_eq!(h.memory.len(), 32);
        assert!(h.gate.token().is_none());
    }
    #[test]
    fn healthy_close_waits_for_exact_durable_retirement_ack() {
        let mut g = active();
        assert_eq!(g.possible_body_token(), Some(&token()));
        g.receive(Reply::RetirementAccepted { token: token() });
        assert!(!g.retirement_accepted(&token()));
        g.receive(Reply::Revoke { token: token() });
        g.frame_presented(1).unwrap();
        assert!(!g.retirement_accepted(&token()));
        let mut stale = token();
        stale.epoch += 1;
        g.receive(Reply::RetirementAccepted { token: stale });
        assert!(!g.retirement_accepted(&token()));
        g.receive(Reply::RetirementAccepted { token: token() });
        assert!(g.retirement_accepted(&token()));
        assert!(g.possible_body_token().is_none());
    }
    #[test]
    fn restored_pane_counter_cannot_alias_an_earlier_window_task() {
        assert_ne!(
            host_scoped_task_id("window-a", "restored-pane", 1),
            host_scoped_task_id("window-b", "restored-pane", 1)
        );
        assert_ne!(
            host_scoped_task_id("window-a", "restored-pane", 1),
            host_scoped_task_id("window-a", "restored-pane", 2)
        );
        assert_eq!(
            host_scoped_task_id("window-a", "restored-pane", 1),
            host_scoped_task_id("window-a", "restored-pane", 1)
        );
    }
    #[test]
    fn withdrawal_ack_is_host_bound_and_new_grant_invalidates_it() {
        let mut g = active();
        g.receive(Reply::WithdrawalAccepted {
            host_id: "other".into(),
            incarnation: 1,
        });
        assert!(!g.withdrawal_accepted());
        g.receive(Reply::WithdrawalAccepted {
            host_id: "h".into(),
            incarnation: 1,
        });
        assert!(g.withdrawal_accepted());
        g.receive(Reply::Grant {
            token: token(),
            revision: 2,
        });
        assert!(!g.withdrawal_accepted());
    }
}

#[cfg(test)]
mod modern_admission_tests {
    use super::*;
    #[test]
    fn native_x11_startup_waits_for_the_mapped_window() {
        let (sender, pending) = mpsc::sync_channel(1);
        let (started, waiting) = mpsc::sync_channel(0);
        let (finished, observed) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            started.send(()).unwrap();
            let stop = std::sync::atomic::AtomicBool::new(false);
            finished
                .send(NativeX11Window::Pending(pending).wait(&stop))
                .unwrap();
        });
        waiting.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            observed.recv_timeout(Duration::from_millis(60)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(NativeX11Startup(sender).resolve(Some(42)));
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(1)).unwrap(),
            Ok(Some(42))
        );
        worker.join().unwrap();
    }

    #[test]
    fn native_x11_startup_distinguishes_ordinary_and_cancelled_windows() {
        use std::sync::atomic::AtomicBool;
        let (sender, pending) = mpsc::sync_channel(1);
        assert!(NativeX11Startup(sender).resolve(Some(0)));
        assert_eq!(
            NativeX11Window::Pending(pending).wait(&AtomicBool::new(false)),
            Ok(None)
        );
        let (sender, pending) = mpsc::sync_channel(1);
        drop(NativeX11Startup(sender));
        assert_eq!(
            NativeX11Window::Pending(pending).wait(&AtomicBool::new(false)),
            Err(())
        );
        let (sender, pending) = mpsc::sync_channel(1);
        assert!(NativeX11Startup(sender).resolve(Some(42)));
        assert_eq!(
            NativeX11Window::Pending(pending).wait(&AtomicBool::new(true)),
            Err(())
        );
    }
    fn unthreaded_native_host() -> (
        SharedHost,
        mpsc::Receiver<Request>,
        mpsc::SyncSender<WorkerEvent>,
    ) {
        let (tx, requests) = mpsc::sync_channel(64);
        let (events, rx) = mpsc::sync_channel(64);
        let host = SharedHost {
            gate: active(),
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
            proactivity: None,
            withdrawal_generation: 0,
            history: Default::default(),
            history_context: None,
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
        (host, requests, events)
    }
    #[test]
    fn confidence_reviews_require_negotiation_and_exact_body_before_reaching_ui() {
        let entry = MemoryEntry {
            id: 12,
            revision: 3,
            scope: MemoryScope::Global,
            key: "build".into(),
            value: "cargo test".into(),
            source_event_id: "verified".into(),
            consent_status: "confirmed".into(),
            created_at: 1,
            expires_at: None,
        };
        for (negotiated, target, valid) in [
            (true, Some(entry.clone()), true),
            (false, Some(entry.clone()), false),
            (true, None, false),
            (
                true,
                Some(MemoryEntry {
                    revision: 4,
                    ..entry.clone()
                }),
                false,
            ),
            (
                true,
                Some(MemoryEntry {
                    id: 13,
                    ..entry.clone()
                }),
                false,
            ),
        ] {
            let (mut host, _requests, events) = unthreaded_native_host();
            host.gate.memory_confidence_supported = negotiated;
            events
                .try_send(WorkerEvent::Reply(Reply::MemoryReview {
                    context: ContextRef {
                        host_id: "test".into(),
                        pane_id: "pane".into(),
                        task_id: None,
                        project_id: None,
                        revision: 1,
                    },
                    review: MemoryReview {
                        id: 1,
                        digest: "digest".into(),
                        generation: 1,
                        change: work_card::memory_confidence_change(&entry, "750", "30").unwrap(),
                        target,
                    },
                }))
                .unwrap();
            assert!(host.poll());
            assert_eq!(host.take_memory().is_some(), valid);
            assert_eq!(host.failed, !valid);
        }
    }

    #[test]
    fn typed_memory_review_routes_only_negotiated_puts() {
        for (negotiated, put) in [(true, true), (false, true), (true, false)] {
            let (mut host, requests, events) = unthreaded_native_host();
            host.gate.memory_typed_supported = negotiated;
            let context = ContextRef {
                host_id: "test".into(),
                pane_id: "pane".into(),
                task_id: None,
                project_id: Some("project".into()),
                revision: 1,
            };
            let scope = MemoryScope::Project("project".into());
            let change = MemoryChange::Put {
                scope: scope.clone(),
                key: "build".into(),
                value: "cargo test --locked".into(),
                source_event_id: "verified".into(),
                expected_revision: None,
                expires_at: None,
            };
            let kind = MemoryManagementKind::Procedure;
            host.send(Request::MemoryProposeTyped {
                context: context.clone(),
                change: change.clone(),
                kind,
            });
            assert_eq!(requests.try_recv().is_ok(), negotiated);
            events
                .try_send(WorkerEvent::Reply(Reply::MemoryTypedReview {
                    context: context.clone(),
                    kind,
                    review: MemoryReview {
                        id: 1,
                        digest: "digest".into(),
                        generation: 1,
                        change: if put {
                            change
                        } else {
                            MemoryChange::Clear { scope }
                        },
                        target: None,
                    },
                }))
                .unwrap();
            assert!(host.poll());
            if negotiated && put {
                let Some(Reply::MemoryTypedReview {
                    context: received,
                    kind: received_kind,
                    review,
                }) = host.take_memory()
                else {
                    panic!("typed review was not delivered");
                };
                assert_eq!(received, context);
                assert_eq!(received_kind, kind);
                let text = work_card::typed_memory_review_text(kind, &review);
                assert!(text.contains("Memory kind · Procedure"));
                assert!(text.contains("build = cargo test --locked"));
                assert!(!host.failed);
            } else {
                assert!(host.take_memory().is_none());
                assert!(host.failed);
            }
        }
    }

    #[test]
    fn native_surface_stop_is_terminal_and_preserves_retirement_fence() {
        let (mut h, requests, events) = unthreaded_native_host();
        h.gate.body_submitted(9);
        let held = h.gate.possible_body_token().cloned();
        assert!(held.is_some());
        h.send(Request::MemoryPause { paused: true });
        h.send(Request::Focus { focused: true });
        h.memory.push_back(Reply::MemoryScopes {
            scopes: vec![],
            next_after: None,
        });
        assert!(h.abandon_native_surface());
        assert!(!h.abandon_native_surface());
        assert!(h.failed && h.stop.load(std::sync::atomic::Ordering::Acquire));
        assert!(!h.gate.admits_work_card());
        assert_eq!(h.gate.possible_body_token(), held.as_ref());
        assert!(!h.gate.retirement_accepted(held.as_ref().unwrap()));
        assert!(h.metadata.lock().unwrap().iter().all(Option::is_none));
        assert!(h.take_memory().is_none());
        events
            .try_send(WorkerEvent::Reply(accepted("stale-rebind", "new-boot")))
            .unwrap();
        events
            .try_send(WorkerEvent::Reply(Reply::Grant {
                token: token(2),
                revision: 2,
            }))
            .unwrap();
        assert!(!h.poll());
        assert!(!h.gate.admits_work_card() && h.gate.token().is_none());
        assert_eq!(h.gate.possible_body_token(), held.as_ref());
        h.send(Request::Recall);
        h.send(Request::MemoryPause { paused: false });
        let queued: Vec<_> = requests.try_iter().collect();
        assert_eq!(queued.len(), 1);
        assert!(matches!(queued[0], Request::MemoryPause { paused: true }));
        // In particular, stopping the native source fabricated no Retired frame.
    }
    fn queued_native_worker() -> (HostWorker<impl Fn()>, Arc<std::sync::atomic::AtomicBool>) {
        let (mut h, requests, events) = unthreaded_native_host();
        h.send(Request::Focus { focused: true });
        h.send(Request::Input {
            active: true,
            selecting: false,
        });
        h.send(Request::MemoryPause { paused: true });
        let stop = h.stop.clone();
        // Keep the unthreaded fixture alive without running its Drop stop path.
        let worker = HostWorker {
            control: Arc::new(ControlWake::new().unwrap()),
            requests,
            events,
            stop: stop.clone(),
            metadata: h.metadata.clone(),
            host: host(),
            wake: || {},
            delegates: true,
            native_x11_window: Some(77),
        };
        h.stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        drop(h);
        (worker, stop)
    }
    #[test]
    fn native_surface_stop_before_flush_sends_no_pending_controls() {
        let (worker, stop) = queued_native_worker();
        stop.store(true, std::sync::atomic::Ordering::Release);
        let mut sent = Vec::new();
        worker
            .flush_pending(|request| {
                sent.push(request);
                Ok(())
            })
            .unwrap();
        assert!(sent.is_empty());
    }
    #[test]
    fn native_surface_stop_during_flush_stops_before_the_next_write() {
        let (worker, stop) = queued_native_worker();
        let mut sent = Vec::new();
        worker
            .flush_pending(|request| {
                sent.push(request);
                stop.store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            })
            .unwrap();
        assert_eq!(sent.len(), 1);
        assert!(matches!(
            sent[0],
            Request::HostMetadata {
                metadata: HostMetadata::Focus { .. },
                ..
            }
        ));
    }

    fn host() -> Host {
        Host {
            id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            retirement: RetirementCapability::NativePresented,
        }
    }
    fn token(epoch: u64) -> Token {
        Token {
            companion_id: "eva".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            boot_id: "boot".into(),
            epoch,
        }
    }
    fn accepted(nonce: &str, boot: &str) -> Reply {
        Reply::HostAccepted {
            boot_id: boot.into(),
            companion_id: "eva".into(),
            session_id: "session".into(),
            features: vec![HostFeature::WithdrawalResumeV1],
            connection_nonce: nonce.into(),
        }
    }
    #[test]
    fn plan_repair_old_coordinator_fallback_preserves_all_previous_features() {
        let latest = worker_features(usize::MAX, true, true);
        let all = worker_features(
            latest
                .iter()
                .position(|feature| *feature == HostFeature::PlanRepairV1)
                .expect("current host feature")
                + 1,
            true,
            true,
        );
        assert_eq!(all.last(), Some(&HostFeature::PlanRepairV1));
        for reason in ["invalid_schema", "invalid_host_features"] {
            assert!(predates_features(
                &[Reply::Rejected {
                    reason: reason.into()
                }],
                false
            ));
        }
        let legacy = worker_features(all.len() - 1, true, true);
        assert_eq!(legacy, &all[..all.len() - 1]);
        assert!(legacy.contains(&HostFeature::CognitionDelegationV1));
        assert_eq!(legacy.last(), Some(&HostFeature::MemoryTypedV1));
        assert!(valid_host_features(&legacy));
        let mut gate = HostGate::new_modern(host());
        let mut accepted_all = accepted("new", "boot");
        if let Reply::HostAccepted { features, .. } = &mut accepted_all {
            *features = all;
        }
        gate.receive(accepted_all);
        assert!(gate.plan_repair_supported());
        gate.disconnect();
        assert!(!gate.plan_repair_supported());
        let mut accepted_old = accepted("old", "boot");
        if let Reply::HostAccepted { features, .. } = &mut accepted_old {
            *features = legacy;
        }
        gate.receive(accepted_old);
        assert!(!gate.plan_repair_supported());
        assert!(gate.memory_typed_supported() && gate.delegation_supported());
        assert!(!worker_features(usize::MAX, false, true).contains(&HostFeature::PlanRepairV1));
    }

    #[test]
    fn local_calm_idle_requires_a_fresh_accepted_handshake() {
        let mut gate = HostGate::new_modern(host());
        assert!(!gate.local_calm_idle());
        let mut reply = accepted("new", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = worker_features(usize::MAX, true, false);
        }
        gate.receive(reply);
        assert!(gate.local_calm_idle());
        gate.disconnect();
        assert!(!gate.local_calm_idle());
        gate.receive(accepted("old", "other"));
        assert!(!gate.local_calm_idle());
    }

    #[test]
    fn report_procedure_capability_precedes_work_pose_and_resets() {
        let mut features = worker_features(usize::MAX, true, false);
        assert_eq!(features.pop(), Some(HostFeature::LocalCalmIdleV1));
        assert_eq!(features.pop(), Some(HostFeature::WorkPoseV1));
        assert_eq!(features.last(), Some(&HostFeature::PlanReportProcedureV1));
        assert_eq!(
            worker_features(features.len() - 1, true, false).last(),
            Some(&HostFeature::PlanRepairEvidenceV1)
        );
        assert!(!worker_features(usize::MAX, false, false)
            .contains(&HostFeature::PlanReportProcedureV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("new", "boot");
        if let Reply::HostAccepted {
            features: actual, ..
        } = &mut reply
        {
            *actual = features;
        }
        gate.receive(reply);
        assert!(gate.plan_report_procedure_supported());
        gate.disconnect();
        assert!(!gate.plan_report_procedure_supported());
    }

    #[test]
    fn repair_evidence_precedes_procedure_and_resets() {
        let mut latest = worker_features(usize::MAX, true, false);
        assert_eq!(latest.pop(), Some(HostFeature::LocalCalmIdleV1));
        assert_eq!(latest.pop(), Some(HostFeature::WorkPoseV1));
        let features = worker_features(latest.len() - 1, true, false);
        assert_eq!(features.last(), Some(&HostFeature::PlanRepairEvidenceV1));
        assert_eq!(
            worker_features(features.len() - 1, true, false).last(),
            Some(&HostFeature::PlanPreparedGoalEvidenceV1)
        );
        assert!(
            !worker_features(usize::MAX, false, false).contains(&HostFeature::PlanRepairEvidenceV1)
        );
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("new", "boot");
        if let Reply::HostAccepted {
            features: actual, ..
        } = &mut reply
        {
            *actual = features;
        }
        gate.receive(reply);
        assert!(gate.plan_repair_evidence_supported());
        gate.disconnect();
        assert!(!gate.plan_repair_evidence_supported());
    }

    #[test]
    fn prepared_goal_evidence_negotiation_appends_and_resets_without_changing_old_tail() {
        let full = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            full.iter()
                .position(|feature| *feature == HostFeature::PlanPreparedGoalEvidenceV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(
            latest.last(),
            Some(&HostFeature::PlanPreparedGoalEvidenceV1)
        );
        let fallback = worker_features(latest.len() - 1, true, false);
        assert_eq!(fallback.last(), Some(&HostFeature::PlanNodePreparationV1));
        assert!(!worker_features(usize::MAX, false, false)
            .contains(&HostFeature::PlanPreparedGoalEvidenceV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("new", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.plan_prepared_goal_evidence_supported());
        gate.disconnect();
        assert!(!gate.plan_prepared_goal_evidence_supported());
    }

    #[test]
    fn transferred_history_capability_requires_transfer_and_downgrades_without_authority() {
        let all = worker_features(usize::MAX, true, false);
        let index = all
            .iter()
            .position(|f| *f == HostFeature::TransferredDialogueHistoryV1)
            .unwrap();
        assert_eq!(all[index - 1], HostFeature::PlanReportRecoveryV1);
        assert_eq!(all[index + 1], HostFeature::PlanNodePreparationV1);
        let mut gate = HostGate::new_modern(host());
        let mut welcome = accepted("new", "boot");
        if let Reply::HostAccepted { features, .. } = &mut welcome {
            *features = all[..=index].to_vec();
        }
        gate.receive(welcome);
        assert!(gate.transferred_dialogue_history_supported());
        gate.disconnect();
        assert!(!gate.transferred_dialogue_history_supported());
        let mut welcome = accepted("old", "boot");
        if let Reply::HostAccepted { features, .. } = &mut welcome {
            *features = all[..index].to_vec();
        }
        gate.receive(welcome);
        assert!(!gate.transferred_dialogue_history_supported());
    }

    #[test]
    fn shared_queue_only_displays_transferred_context_after_negotiated_matching_import() {
        use companion_protocol::history::{End, Entry, Route, Scope, Text};
        for negotiated in [false, true] {
            let (mut h, requests, events) = unthreaded_native_host();
            h.gate.history_supported = true;
            h.gate.conversation_transfer_supported = true;
            h.gate.transferred_dialogue_history_supported = negotiated;
            let context = ContextRef {
                host_id: "h".into(),
                pane_id: "receiver".into(),
                task_id: None,
                project_id: Some("project".into()),
                revision: 1,
            };
            h.send(Request::ContextObserved {
                context: context.clone(),
            });
            h.send(Request::ConversationTransferImport {
                context: context.clone(),
                code: "a".repeat(32),
            });
            assert!(requests
                .try_iter()
                .any(|r| matches!(r, Request::ConversationTransferImport { .. })));
            events
                .send(WorkerEvent::Reply(Reply::ConversationTransfer {
                    context: context.clone(),
                    status: "imported".into(),
                    code: None,
                }))
                .unwrap();
            h.poll();
            // Clearing ordinary dialogue display after Import must retain the exact grant.
            h.history.clear();
            let entry = Entry {
                cursor: "a".repeat(64),
                turn_id: "imported-turn".into(),
                created_at_ms: 1,
                route: Route::Text,
                source: Some(ContextRef {
                    host_id: "source-host".into(),
                    pane_id: "source-pane".into(),
                    ..context.clone()
                }),
                text: Text::Shown,
                input: Some("reviewed question".into()),
                reply: Some("reviewed answer".into()),
                generated: true,
                displayed: true,
                interrupted: false,
                finished: true,
                end: Some(End::ResponseComplete),
                recovered_after_restart: false,
                generated_samples: None,
                confirmed_played_samples: None,
                receipts: None,
            };
            {
                let page = |h: &mut SharedHost| {
                    h.request_history(&context, false).unwrap();
                    let request = requests
                        .try_iter()
                        .find(|r| matches!(r, Request::DialogueHistory { .. }))
                        .unwrap();
                    let Request::DialogueHistory { request_id, .. } = request else {
                        unreachable!()
                    };
                    events
                        .send(WorkerEvent::Reply(Reply::DialogueHistory {
                            request_id,
                            context: context.clone(),
                            scope: Scope::Context,
                            status: "ok".into(),
                            entries: vec![entry.clone()],
                            next_before: None,
                        }))
                        .unwrap();
                    h.poll();
                    !h.history.entries().is_empty()
                };
                assert_eq!(page(&mut h), negotiated);
                events
                    .send(WorkerEvent::Reply(Reply::DialogueHistoryWithdrawn {
                        reason: "desktop_locked_or_unknown".into(),
                    }))
                    .unwrap();
                h.poll();
                assert!(h.history.entries().is_empty());
                assert_eq!(page(&mut h), negotiated);
            }
            h.send(Request::ConversationControl {
                context: context.clone(),
                action: companion_protocol::ConversationAction::New,
            });
            h.request_history(&context, false).unwrap();
            let request = requests
                .try_iter()
                .find(|r| matches!(r, Request::DialogueHistory { .. }))
                .unwrap();
            let Request::DialogueHistory { request_id, .. } = request else {
                unreachable!()
            };
            events
                .send(WorkerEvent::Reply(Reply::DialogueHistory {
                    request_id,
                    context,
                    scope: Scope::Context,
                    status: "ok".into(),
                    entries: vec![entry],
                    next_before: None,
                }))
                .unwrap();
            h.poll();
            assert!(h.history.entries().is_empty());
        }
    }

    #[test]
    fn node_preparation_is_an_appended_delegating_capability_and_resets() {
        let full = worker_features(usize::MAX, true, false);
        let all = worker_features(
            full.iter()
                .position(|feature| *feature == HostFeature::PlanNodePreparationV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(all.last(), Some(&HostFeature::PlanNodePreparationV1));
        let old = worker_features(all.len() - 1, true, false);
        assert_eq!(old.last(), Some(&HostFeature::TransferredDialogueHistoryV1));
        assert!(valid_host_features(&all));
        assert!(!worker_features(usize::MAX, false, false)
            .contains(&HostFeature::PlanNodePreparationV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("prepare", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = all;
        }
        gate.receive(reply);
        assert!(gate.plan_node_preparation_supported());
        gate.disconnect();
        assert!(!gate.plan_node_preparation_supported());
        let mut reply = accepted("old", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = old;
        }
        gate.receive(reply);
        assert!(!gate.plan_node_preparation_supported());
    }

    #[test]
    fn report_recovery_capability_resets_and_falls_back_to_active_recovery() {
        let all = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            all.iter()
                .position(|feature| *feature == HostFeature::PlanReportRecoveryV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(latest.last(), Some(&HostFeature::PlanReportRecoveryV1));
        let fallback = worker_features(latest.len() - 1, true, false);
        assert_eq!(fallback.last(), Some(&HostFeature::PlanRecoveryV1));
        assert!(
            !worker_features(usize::MAX, false, false).contains(&HostFeature::PlanReportRecoveryV1)
        );
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("report-recovery", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.plan_report_recovery_supported());
        gate.disconnect();
        assert!(!gate.plan_report_recovery_supported());
        let mut reply = accepted("active-recovery", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = fallback;
        }
        gate.receive(reply);
        assert!(!gate.plan_report_recovery_supported());
        assert!(gate.plan_recovery_supported());
    }

    #[test]
    fn recovery_capability_resets_and_falls_back_to_prior_report_features() {
        let all = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            all.iter()
                .position(|feature| *feature == HostFeature::PlanRecoveryV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(latest.last(), Some(&HostFeature::PlanRecoveryV1));
        let fallback = worker_features(latest.len() - 1, true, false);
        assert_eq!(fallback.last(), Some(&HostFeature::PlanReportReleaseV1));
        assert!(!worker_features(usize::MAX, false, false).contains(&HostFeature::PlanRecoveryV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("recovery", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.plan_recovery_supported());
        gate.disconnect();
        assert!(!gate.plan_recovery_supported());
        let mut reply = accepted("reports", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = fallback;
        }
        gate.receive(reply);
        assert!(!gate.plan_recovery_supported());
        assert!(gate.plan_report_release_supported());
    }

    #[test]
    fn report_release_capability_resets_and_falls_back_without_changing_retention() {
        let all = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            all.iter()
                .position(|feature| *feature == HostFeature::PlanReportReleaseV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(latest.last(), Some(&HostFeature::PlanReportReleaseV1));
        let fallback = worker_features(latest.len() - 1, true, false);
        assert_eq!(fallback.last(), Some(&HostFeature::PlanReportRetentionV1));
        assert!(
            !worker_features(usize::MAX, false, false).contains(&HostFeature::PlanReportReleaseV1)
        );
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("release", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.plan_report_release_supported());
        gate.disconnect();
        assert!(!gate.plan_report_release_supported());
        let mut reply = accepted("retention", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = fallback;
        }
        gate.receive(reply);
        assert!(!gate.plan_report_release_supported());
        assert!(gate.plan_report_retention_supported());
        assert!(gate.retained_plan_reports_supported());
    }

    #[test]
    fn report_retention_capability_resets_and_falls_back_to_report_reads() {
        let all = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            all.iter()
                .position(|feature| *feature == HostFeature::PlanReportRetentionV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(latest.last(), Some(&HostFeature::PlanReportRetentionV1));
        let fallback = worker_features(latest.len() - 1, true, false);
        assert_eq!(fallback.last(), Some(&HostFeature::RetainedPlanReportsV1));
        assert!(!worker_features(usize::MAX, false, false)
            .contains(&HostFeature::PlanReportRetentionV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("retention", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.plan_report_retention_supported());
        gate.disconnect();
        assert!(!gate.plan_report_retention_supported());
        let mut reply = accepted("read-only", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = fallback;
        }
        gate.receive(reply);
        assert!(!gate.plan_report_retention_supported());
        assert!(gate.retained_plan_reports_supported());
    }

    #[test]
    fn retained_report_capability_falls_back_and_resets_with_the_connection() {
        let all = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            all.iter()
                .position(|feature| *feature == HostFeature::RetainedPlanReportsV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(latest.last(), Some(&HostFeature::RetainedPlanReportsV1));
        let fallback = worker_features(latest.len() - 1, true, false);
        assert_eq!(fallback.last(), Some(&HostFeature::PlanValidationNoticesV1));
        assert!(!worker_features(usize::MAX, false, false)
            .contains(&HostFeature::RetainedPlanReportsV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("reports", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.retained_plan_reports_supported());
        gate.disconnect();
        assert!(!gate.retained_plan_reports_supported());
        let mut reply = accepted("previous", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = fallback;
        }
        gate.receive(reply);
        assert!(!gate.retained_plan_reports_supported());
        assert!(gate.plan_validation_notices_supported);
    }

    #[test]
    fn plan_validation_capability_falls_back_without_losing_existing_features() {
        let all = worker_features(usize::MAX, true, false);
        let latest = worker_features(
            all.iter()
                .position(|feature| *feature == HostFeature::PlanValidationNoticesV1)
                .expect("current host feature")
                + 1,
            true,
            false,
        );
        assert_eq!(latest.last(), Some(&HostFeature::PlanValidationNoticesV1));
        let fallback = worker_features(latest.len() - 1, true, false);
        assert!(fallback.contains(&HostFeature::TerminalHostNoticesV1));
        assert!(fallback.contains(&HostFeature::ProjectNoticesV1));
        assert!(fallback.contains(&HostFeature::CognitionDelegationV1));
        let mut gate = HostGate::new_modern(host());
        let mut reply = accepted("n1", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = latest;
        }
        gate.receive(reply);
        assert!(gate.plan_validation_notices_supported);
        gate.disconnect();
        assert!(!gate.plan_validation_notices_supported);
        let mut reply = accepted("n2", "boot");
        if let Reply::HostAccepted { features, .. } = &mut reply {
            *features = fallback;
        }
        gate.receive(reply);
        assert!(!gate.plan_validation_notices_supported);
        assert!(gate.terminal_host_notices_supported);
    }

    #[test]
    fn terminal_host_notices_require_current_negotiation_and_fall_back_to_project_notices() {
        let mut gate = HostGate::new_modern(host());
        gate.receive(accepted("old", "boot"));
        assert!(!gate.terminal_host_notices_supported);
        let latest = worker_features(usize::MAX, true, true);
        let all = worker_features(
            latest
                .iter()
                .position(|feature| *feature == HostFeature::TerminalHostNoticesV1)
                .expect("current host feature")
                + 1,
            true,
            true,
        );
        assert_eq!(all.last(), Some(&HostFeature::TerminalHostNoticesV1));
        let fallback = worker_features(all.len() - 1, true, true);
        assert_eq!(fallback.last(), Some(&HostFeature::ProjectNoticesV1));
        assert!(fallback.contains(&HostFeature::AgentTaskProgressV1));
        assert!(valid_host_features(&fallback));
        let mut modern = accepted("modern", "boot");
        if let Reply::HostAccepted { features, .. } = &mut modern {
            *features = all;
        }
        gate.receive(modern);
        assert!(gate.terminal_host_notices_supported);
        gate.disconnect();
        assert!(!gate.terminal_host_notices_supported);
        gate.receive(accepted("reconnected-old", "boot"));
        assert!(!gate.terminal_host_notices_supported);
    }

    #[test]
    fn project_notices_are_opted_in_per_connection_and_fallback_preserves_prior_capabilities() {
        let mut gate = HostGate::new_modern(host());
        gate.receive(accepted("legacy", "boot"));
        assert!(!gate.project_notices_supported);
        let latest = worker_features(usize::MAX, true, true);
        let all = worker_features(
            latest
                .iter()
                .position(|feature| *feature == HostFeature::ProjectNoticesV1)
                .expect("current host feature")
                + 1,
            true,
            true,
        );
        assert_eq!(all.last(), Some(&HostFeature::ProjectNoticesV1));
        let fallback = worker_features(all.len() - 1, true, true);
        assert_eq!(fallback.last(), Some(&HostFeature::AgentTaskProgressV1));
        assert!(valid_host_features(&fallback));
        let mut modern = accepted("modern", "boot");
        if let Reply::HostAccepted { features, .. } = &mut modern {
            *features = all;
        }
        gate.receive(modern);
        assert!(gate.project_notices_supported);
        gate.disconnect();
        assert!(!gate.project_notices_supported);
        gate.receive(accepted("reconnected-legacy", "boot"));
        assert!(!gate.project_notices_supported);
    }

    #[test]
    fn confidence_controls_require_current_connection_negotiation() {
        let mut gate = HostGate::new_modern(host());
        gate.receive(accepted("n1", "boot"));
        assert!(!gate.memory_confidence_supported());
        let mut extended = accepted("n2", "boot");
        if let Reply::HostAccepted { features, .. } = &mut extended {
            *features = worker_features(usize::MAX, false, false);
        }
        gate.receive(extended);
        assert!(gate.memory_confidence_supported());
        gate.disconnect();
        assert!(!gate.memory_confidence_supported());
        gate.receive(accepted("n3", "boot"));
        assert!(!gate.memory_confidence_supported());
    }

    #[test]
    fn typed_memory_controls_require_current_connection_negotiation() {
        let mut gate = HostGate::new_modern(host());
        let mut extended = accepted("typed", "boot");
        if let Reply::HostAccepted { features, .. } = &mut extended {
            *features = worker_features(usize::MAX, false, false);
            let typed = features
                .iter()
                .position(|f| *f == HostFeature::MemoryTypedV1)
                .unwrap();
            let legacy = &features[..typed];
            assert!(valid_host_features(legacy));
            assert!(!legacy.contains(&HostFeature::MemoryTypedV1));
        }
        gate.receive(extended);
        assert!(gate.memory_typed_supported());
        gate.disconnect();
        gate.receive(accepted("legacy", "boot"));
        assert!(!gate.memory_typed_supported());
    }

    #[test]
    fn history_is_available_only_on_a_connection_that_negotiated_it() {
        let mut gate = HostGate::new_modern(host());
        gate.receive(accepted("n1", "boot"));
        assert!(!gate.history_supported());
        let mut extended = accepted("n2", "boot");
        if let Reply::HostAccepted { features, .. } = &mut extended {
            features.push(HostFeature::DialogueHistoryV1);
        }
        gate.receive(extended);
        assert!(gate.history_supported());
        gate.disconnect();
        assert!(!gate.history_supported());
        let mut alone = accepted("n3", "boot");
        if let Reply::HostAccepted { features, .. } = &mut alone {
            *features = vec![HostFeature::DialogueHistoryV1];
        }
        gate.receive(alone);
        assert!(!gate.history_supported());
        assert_eq!(gate.status, "Eva host capabilities unavailable");
    }
    #[test]
    fn only_a_pre_admission_schema_rejection_drops_the_history_request() {
        let schema = [Reply::Rejected {
            reason: "invalid_schema".into(),
        }];
        assert!(predates_features(&schema, false));
        assert!(!predates_features(&schema, true), "after admission");
        assert!(!predates_features(
            &[Reply::Rejected {
                reason: "host_already_connected".into()
            }],
            false
        ));
        assert_eq!(
            worker_features(1, false, false),
            [HostFeature::WithdrawalResumeV1]
        );
        for delegates in [true, false] {
            for native_x11 in [true, false] {
                let all = worker_features(usize::MAX, delegates, native_x11);
                assert_eq!(all.contains(&HostFeature::CognitionDelegationV1), delegates);
                let compaction = all
                    .iter()
                    .position(|f| *f == HostFeature::ConversationCompactionV1)
                    .unwrap();
                let without_progress = &all[..=compaction];
                let common =
                    &without_progress[..without_progress.len() - 1 - usize::from(delegates)];
                assert!(common.ends_with(COMMON_EXTENSIONS));
                assert_eq!(
                    without_progress.contains(&HostFeature::PlanRepairV1),
                    delegates
                );
                assert_eq!(
                    without_progress.last(),
                    Some(&HostFeature::ConversationCompactionV1)
                );
                assert_eq!(all.contains(&HostFeature::AgentTaskProgressV1), delegates);
                assert_eq!(all.contains(&HostFeature::RetainedPlanReportsV1), delegates);
                assert_eq!(all.contains(&HostFeature::PlanReportRetentionV1), delegates);
                assert_eq!(all.contains(&HostFeature::PlanReportReleaseV1), delegates);
                assert_eq!(all.contains(&HostFeature::PlanRecoveryV1), delegates);
                assert_eq!(all.contains(&HostFeature::PlanReportRecoveryV1), delegates);
                assert_eq!(
                    all.get(all.len() - 3),
                    Some(if delegates {
                        &HostFeature::PlanReportProcedureV1
                    } else {
                        &HostFeature::TransferredDialogueHistoryV1
                    })
                );
                assert_eq!(all.get(all.len() - 2), Some(&HostFeature::WorkPoseV1));
                assert_eq!(all.last(), Some(&HostFeature::LocalCalmIdleV1));
                let fallback = worker_features(all.len() - 1, delegates, native_x11);
                assert_eq!(fallback.contains(&HostFeature::X11LossV1), native_x11);
                assert_eq!(fallback.last(), all.get(all.len() - 2));
                assert_eq!(fallback, all[..all.len() - 1]);
                for level in 1..=all.len() {
                    assert!(valid_host_features(&worker_features(
                        level, delegates, native_x11
                    )));
                }
            }
        }
    }
    fn ready(nonce: &str, intent: u64, retired_token: Option<Token>) -> Reply {
        Reply::WithdrawalReady {
            connection_nonce: nonce.into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            intent,
            retired_token,
        }
    }
    fn resumed(
        nonce: &str,
        intent: u64,
        retired_token: Option<Token>,
        admission_epoch: u64,
    ) -> Reply {
        Reply::WithdrawalResumed {
            connection_nonce: nonce.into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            intent,
            retired_token,
            admission_epoch,
        }
    }
    fn active() -> HostGate {
        let mut gate = HostGate::new_modern(host());
        assert!(matches!(
            gate.receive(accepted("connection", "boot")),
            Some(Request::ActivateHost { .. })
        ));
        gate.receive(Reply::HostActivated {
            connection_nonce: "connection".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "surface".into(),
            admission_epoch: 1,
        });
        gate.receive(Reply::Grant {
            token: token(1),
            revision: 1,
        });
        assert_eq!(gate.token(), Some(&token(1)));
        gate
    }
    fn retire(gate: &mut HostGate) {
        gate.begin_frame(10);
        gate.receive(Reply::Revoke { token: token(1) });
        assert!(gate.frame_presented(10).is_none());
        assert!(matches!(
            gate.frame_presented(11),
            Some(Request::Retired {
                token: Token { epoch: 1, .. },
                presentation_serial: 11
            })
        ));
        gate.receive(Reply::RetirementAccepted { token: token(1) });
    }
    #[test]
    fn connection_loss_never_erases_a_possible_body() {
        let mut gate = HostGate::new_modern(host());
        assert!(!gate.has_connection());
        gate = active();
        assert!(gate.has_connection());
        gate.disconnect();
        assert!(!gate.has_connection());
        assert_eq!(gate.possible_body_token(), Some(&token(1)));
        assert!(!gate.withdrawal_accepted());
    }
    #[test]
    fn cancel_keeps_exact_proof_and_requires_bound_resume_ack_before_new_grant() {
        let mut gate = active();
        let connection = gate.connection_generation();
        let admission = gate.admission_generation();
        gate.begin_withdrawal();
        assert!(gate.token().is_none());
        assert!(!gate.accepts_callback(&token(1)));
        assert!(matches!(
            gate.next_control(),
            Some(Request::WithdrawIntent {
                intent: 1,
                previous_token: Some(_),
                ..
            })
        ));
        gate.cancel_withdrawal();
        assert!(gate.next_control().is_none());
        gate.receive(ready("connection", 1, Some(token(1))));
        assert!(!gate.withdrawal_accepted());
        retire(&mut gate);
        assert!(matches!(
            gate.receive(ready("connection", 1, Some(token(1)))),
            Some(Request::ResumeWithdrawal { intent: 1, .. })
        ));
        assert!(!gate.withdrawal_accepted());
        assert!(gate.token().is_none());
        gate.receive(resumed("old-connection", 1, Some(token(1)), 2));
        assert!(gate.withdrawal_pending());
        gate.receive(resumed("connection", 2, Some(token(1)), 2));
        assert!(gate.withdrawal_pending());
        gate.receive(resumed("connection", 1, Some(token(2)), 2));
        assert!(gate.withdrawal_pending());
        gate.receive(resumed("connection", 1, Some(token(1)), 2));
        assert!(!gate.withdrawal_pending());
        assert_eq!(gate.connection_generation(), connection);
        assert!(gate.admission_generation() > admission);
        assert!(gate.retirement_accepted(&token(1)));
        assert!(gate.token().is_none());
        gate.receive(Reply::Grant {
            token: token(2),
            revision: 2,
        });
        assert_eq!(gate.token(), Some(&token(2)));
        assert!(!gate.accepts_callback(&token(1)));
    }
    #[test]
    fn idle_withdrawal_ack_cannot_skip_an_existing_surface_obligation() {
        let mut gate = active();
        gate.begin_withdrawal();
        gate.next_control();
        gate.cancel_withdrawal();
        gate.receive(ready("connection", 1, None));
        assert!(!gate.withdrawal_accepted());
        assert!(gate.next_control().is_none());
        gate.receive(Reply::WithdrawalAccepted {
            host_id: "h".into(),
            incarnation: 1,
        });
        assert!(!gate.withdrawal_accepted());
    }
    #[test]
    fn fresh_close_while_resume_is_in_flight_gets_a_new_intent_and_no_auto_exit() {
        let mut gate = active();
        gate.begin_withdrawal();
        gate.next_control();
        retire(&mut gate);
        gate.receive(ready("connection", 1, Some(token(1))));
        assert!(gate.withdrawal_accepted());
        gate.cancel_withdrawal();
        assert!(matches!(
            gate.next_control(),
            Some(Request::ResumeWithdrawal { intent: 1, .. })
        ));
        gate.begin_withdrawal();
        assert!(!gate.withdrawal_accepted());
        assert!(matches!(
            gate.receive(resumed("connection", 1, Some(token(1)), 2)),
            Some(Request::WithdrawIntent {
                intent: 2,
                previous_token: None,
                ..
            })
        ));
        gate.receive(ready("connection", 1, Some(token(1))));
        assert!(!gate.withdrawal_accepted());
        gate.receive(ready("connection", 2, None));
        assert!(gate.withdrawal_accepted());
        assert!(gate.token().is_none());
    }
    #[test]
    fn latest_cancel_cancels_a_queued_reclose_without_discarding_retirement() {
        let mut gate = active();
        gate.begin_withdrawal();
        gate.next_control();
        retire(&mut gate);
        gate.receive(ready("connection", 1, Some(token(1))));
        gate.cancel_withdrawal();
        gate.next_control();
        gate.begin_withdrawal();
        gate.cancel_withdrawal();
        assert!(gate
            .receive(resumed("connection", 1, Some(token(1)), 2))
            .is_none());
        assert!(!gate.withdrawal_pending());
        assert!(gate.retirement_accepted(&token(1)));
    }
    #[test]
    fn reconnect_preserves_cancel_and_old_token_but_rebinds_all_control_nonces() {
        let mut gate = active();
        gate.begin_withdrawal();
        gate.next_control();
        gate.cancel_withdrawal();
        gate.begin_frame(4);
        gate.receive(Reply::Revoke { token: token(1) });
        gate.frame_presented(5);
        gate.disconnect();
        assert!(
            matches!(gate.receive(accepted("new-connection","new-boot")),Some(Request::WithdrawIntent {connection_nonce,intent:1,previous_token:Some(token),..}) if connection_nonce=="new-connection" && token.epoch==1)
        );
        gate.receive(ready("connection", 1, Some(token(1))));
        assert!(gate.withdrawal_pending());
        assert!(gate.next_control().is_none());
        assert!(matches!(
            gate.frame_presented(6),
            Some(Request::Retired {
                token: Token { epoch: 1, .. },
                ..
            })
        ));
        gate.receive(Reply::RetirementAccepted { token: token(1) });
        assert!(
            matches!(gate.receive(ready("new-connection",1,Some(token(1)))),Some(Request::ResumeWithdrawal {connection_nonce,..}) if connection_nonce=="new-connection")
        );
        gate.receive(resumed("connection", 1, Some(token(1)), 1));
        assert!(gate.withdrawal_pending());
        gate.receive(resumed("new-connection", 1, Some(token(1)), 1));
        assert!(!gate.withdrawal_pending());
        assert_eq!(gate.host_id(), "h");
    }
    #[test]
    fn duplicate_revoke_preserves_an_inflight_native_clearance_and_submitted_proof() {
        let mut gate = active();
        gate.begin_withdrawal();
        gate.next_control();
        gate.begin_frame(10);
        gate.receive(Reply::Revoke { token: token(1) });
        assert_eq!(gate.pending_retirement_boundary(), Some((&token(1), 10)));
        // Frame 11 is genuinely in flight. A duplicate received in frame 15
        // must not make that original exact-token native proof impossible.
        gate.begin_frame(15);
        gate.receive(Reply::Revoke { token: token(1) });
        assert_eq!(gate.pending_retirement_boundary(), Some((&token(1), 10)));
        assert!(
            matches!(gate.frame_presented(11), Some(Request::Retired { token, presentation_serial:11 }) if token.epoch==1)
        );
        gate.receive(Reply::Revoke { token: token(1) });
        assert!(gate.pending_retirement_boundary().is_none());
        assert!(gate.token().is_none());
    }
    #[test]
    fn new_connection_requires_fresh_native_boundary_for_the_same_old_token() {
        let mut gate = active();
        gate.begin_frame(10);
        gate.receive(Reply::Revoke { token: token(1) });
        gate.begin_frame(20);
        gate.disconnect();
        gate.receive(accepted("new-connection", "new-boot"));
        assert_eq!(gate.pending_retirement_boundary(), Some((&token(1), 20)));
        gate.receive(Reply::Revoke { token: token(1) });
        assert_eq!(gate.pending_retirement_boundary(), Some((&token(1), 20)));
        assert!(gate.frame_presented(11).is_none());
        assert!(gate.frame_presented(20).is_none());
        assert!(
            matches!(gate.frame_presented(21), Some(Request::Retired { token, .. }) if token.epoch==1)
        );
        assert!(gate.token().is_none());
    }
    #[test]
    fn initial_admission_requires_capability_and_activation_ack() {
        let mut gate = HostGate::new_modern(host());
        gate.receive(Reply::Accepted {
            boot_id: "boot".into(),
            companion_id: "eva".into(),
            session_id: "session".into(),
        });
        gate.receive(Reply::Grant {
            token: token(1),
            revision: 1,
        });
        assert!(gate.token().is_none());
        gate.receive(accepted("connection", "boot"));
        gate.receive(Reply::Grant {
            token: token(1),
            revision: 1,
        });
        assert!(gate.token().is_none());
        assert!(gate.token.is_none());
    }
}

#[cfg(test)]
mod cancel_key_tests {
    use super::*;
    #[test]
    fn repeat_and_release_stay_owned_after_the_dialog_is_gone() {
        let mut lease = CancelKeyLease::default();
        assert_eq!(lease.press(true, false), CancelKeyAction::Cancel);
        assert_eq!(lease.press(false, true), CancelKeyAction::Suppress);
        assert_eq!(lease.press(false, false), CancelKeyAction::Suppress);
        assert!(lease.release(true));
        assert_eq!(lease.press(false, false), CancelKeyAction::Pass);
        assert!(!lease.release(true));
    }
    #[test]
    fn both_blur_release_orders_require_a_focused_release_before_terminal_escape() {
        for release_first in [true, false] {
            let mut lease = CancelKeyLease::default();
            lease.press(true, false);
            if release_first {
                assert!(lease.release(true));
                lease.focus_lost();
            } else {
                lease.focus_lost();
                assert!(lease.release(false));
            }
            assert_eq!(lease.press(false, false), CancelKeyAction::Suppress);
            assert_eq!(lease.press(true, true), CancelKeyAction::Suppress);
            assert!(lease.release(true));
            assert_eq!(lease.press(false, false), CancelKeyAction::Pass);
        }
    }
    #[test]
    fn work_owned_escape_passes_and_an_old_hold_cannot_cancel_a_new_intent() {
        let mut lease = CancelKeyLease::default();
        assert_eq!(lease.press(false, false), CancelKeyAction::Pass);
        assert_eq!(lease.press(true, false), CancelKeyAction::Cancel);
        assert_eq!(lease.press(true, true), CancelKeyAction::Suppress);
        lease.release(true);
        assert_eq!(lease.press(true, false), CancelKeyAction::Cancel);
        lease.release(true);
        lease.other_input();
        lease.focus_lost();
        assert_eq!(lease.press(false, false), CancelKeyAction::Pass);
    }
}

#[cfg(test)]
mod queued_grant_tests {
    use super::*;
    #[test]
    fn an_already_queued_new_grant_changes_the_required_token_without_accepting_old_proof() {
        let h = Host {
            id: "h".into(),
            incarnation: 1,
            surface_id: "s".into(),
            retirement: RetirementCapability::NativePresented,
        };
        let token = |epoch| Token {
            companion_id: "eva".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "s".into(),
            boot_id: "b".into(),
            epoch,
        };
        let mut gate = HostGate::new_modern(h);
        gate.receive(Reply::HostAccepted {
            boot_id: "b".into(),
            companion_id: "eva".into(),
            session_id: "session".into(),
            features: vec![HostFeature::WithdrawalResumeV1],
            connection_nonce: "n".into(),
        });
        gate.receive(Reply::HostActivated {
            connection_nonce: "n".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "s".into(),
            admission_epoch: 1,
        });
        gate.receive(Reply::Grant {
            token: token(1),
            revision: 1,
        });
        gate.begin_frame(10);
        gate.receive(Reply::Revoke { token: token(1) });
        gate.frame_presented(11);
        gate.begin_withdrawal();
        gate.next_control();
        // Authority has retired epoch 1 and queued epoch 2 before it sees
        // withdrawal. Its old acknowledgement has not reached this GUI yet.
        gate.receive(Reply::Grant {
            token: token(2),
            revision: 2,
        });
        assert!(gate.token().is_none());
        gate.begin_frame(12);
        gate.receive(Reply::Revoke { token: token(2) });
        gate.receive(Reply::RetirementAccepted { token: token(1) });
        let ready = |retired_token| Reply::WithdrawalReady {
            connection_nonce: "n".into(),
            host_id: "h".into(),
            incarnation: 1,
            surface_id: "s".into(),
            intent: 1,
            retired_token: Some(retired_token),
        };
        gate.receive(ready(token(1)));
        assert!(!gate.withdrawal_accepted());
        assert!(matches!(
            gate.frame_presented(13),
            Some(Request::Retired {
                token: Token { epoch: 2, .. },
                ..
            })
        ));
        gate.receive(Reply::RetirementAccepted { token: token(2) });
        gate.receive(ready(token(2)));
        assert!(gate.withdrawal_accepted());
        assert!(!gate.retirement_accepted(&token(1)));
    }
}
