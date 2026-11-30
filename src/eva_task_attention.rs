//! Local task navigation for Eva's work card, derived from workspace facts.
use companion_host::ContextRef;
use jterm_core::{
    agent_task::{TaskId, TaskStatus, TaskValidationStatus},
    agent_workspace::{ConversationId, ConversationKind, WorkspaceAttention, WorkspaceRow},
};
use std::{cmp::Reverse, collections::HashSet};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Reason {
    Approval,
    Reply,
    Conflict,
    ExecutionFailed,
    ValidationFailed,
    ValidationNeedsReview,
    OutcomeUnknown,
    VerifiedForReview,
    AwaitingReview,
    ReadyToStart,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Approval => "Review permission request",
            Self::Reply => "Reply requested",
            Self::Conflict => "Check current owner",
            Self::ExecutionFailed => "Task failed",
            Self::ValidationFailed => "Validation failed",
            Self::ValidationNeedsReview => "Validation needs review",
            Self::OutcomeUnknown => "Result unconfirmed",
            Self::VerifiedForReview => "Validation passed · awaiting your review",
            Self::AwaitingReview => "Awaiting your review",
            Self::ReadyToStart => "Waiting for you to start",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Item {
    pub task_id: TaskId,
    pub conversation: ConversationId,
    pub title: String,
    pub reason: Reason,
    updated_at_ms: u64,
}

impl Item {
    pub fn same_destination(&self, other: &Self) -> bool {
        self.task_id == other.task_id
            && self.conversation == other.conversation
            && self.reason == other.reason
            && self.title == other.title
    }
}

/// Callers provide current rows from their native task store or hosted task
/// catalog. A project link must come from a verified native task binding.
pub(crate) fn for_row(
    row: &WorkspaceRow,
    scope: Option<&ContextRef>,
    verified_project: Option<&str>,
) -> Option<Item> {
    let task_id = row.facts.task_id?;
    if row.kind != ConversationKind::Task
        || row.archived
        || row.facts.task_accepted
        || matches!(
            row.facts.task_status,
            Some(TaskStatus::Completed | TaskStatus::Cancelled | TaskStatus::Archived)
        )
    {
        return None;
    }
    let project = scope.and_then(|scope| scope.project_id.as_deref());
    if verified_project.is_some() && verified_project != project {
        return None;
    }
    if project.is_some() && verified_project.is_none() {
        let exact_task = scope.and_then(|scope| scope.task_id.as_deref());
        if exact_task != Some(task_id.to_string().as_str()) {
            return None;
        }
    }

    let facts = &row.facts;
    let reason = match row.attention() {
        Some(WorkspaceAttention::Approval) => {
            if facts.approval_id.is_none() {
                return None;
            }
            Reason::Approval
        }
        Some(WorkspaceAttention::Reply) => {
            if !facts.agent_stream && !facts.agent_terminal {
                return None;
            }
            Reason::Reply
        }
        Some(WorkspaceAttention::Conflict) => Reason::Conflict,
        Some(WorkspaceAttention::Failed) => Reason::ExecutionFailed,
        Some(WorkspaceAttention::Interrupted) => Reason::OutcomeUnknown,
        Some(WorkspaceAttention::Validation) => match facts.validation_status {
            Some(TaskValidationStatus::Failed) => Reason::ValidationFailed,
            _ => Reason::ValidationNeedsReview,
        },
        Some(WorkspaceAttention::Review) => match facts.validation_status {
            Some(TaskValidationStatus::Passed) => Reason::VerifiedForReview,
            _ => Reason::AwaitingReview,
        },
        None if facts.task_status == Some(TaskStatus::Created)
            && !facts.preparing
            && !row.runtime.is_live() =>
        {
            Reason::ReadyToStart
        }
        None => return None,
    };
    Some(Item {
        task_id,
        conversation: row.id.clone(),
        title: jterm_core::review_input::safe_inline_display(&row.title, 180),
        reason,
        updated_at_ms: row.updated_at_ms,
    })
}

/// Keep one destination per task. A hosted row should replace its local
/// replica before projection so an ended request cannot survive as a duplicate.
pub(crate) fn ordered(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by_key(|item| Reverse(item.updated_at_ms));
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(item.task_id));
    items.sort_by(|a, b| {
        (a.reason, Reverse(a.updated_at_ms), &a.title).cmp(&(
            b.reason,
            Reverse(b.updated_at_ms),
            &b.title,
        ))
    });
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use jterm_core::agent_workspace::{RuntimeState, WorkspaceFacts};

    fn row(title: &str, updated_at_ms: u64) -> WorkspaceRow {
        let id = TaskId::new();
        WorkspaceRow {
            id: ConversationId(format!("test:{id}")),
            kind: ConversationKind::Task,
            title: title.into(),
            provider: "Fixture".into(),
            cwd: String::new(),
            preview: String::new(),
            updated_at_ms,
            archived: false,
            pinned: false,
            tags: vec![],
            runtime: RuntimeState::Idle,
            facts: WorkspaceFacts {
                task_id: Some(id),
                task_status: Some(TaskStatus::Created),
                ..WorkspaceFacts::default()
            },
        }
    }

    #[test]
    fn projects_require_a_verified_link_or_the_exact_current_task() {
        let row = row("Draft", 5);
        let mut scope = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("alpha".into()),
            revision: 1,
        };
        assert!(for_row(&row, None, None).is_some());
        assert!(for_row(&row, None, Some("alpha")).is_none());
        assert!(for_row(&row, Some(&scope), None).is_none());
        assert!(for_row(&row, Some(&scope), Some("alpha")).is_some());
        scope.task_id = row.facts.task_id.map(|id| id.to_string());
        assert!(for_row(&row, Some(&scope), None).is_some());
        assert!(for_row(&row, Some(&scope), Some("beta")).is_none());
    }

    #[test]
    fn live_blockers_precede_validation_review_and_saved_drafts() {
        let draft = row("New draft", 10);
        let mut approval = row("Request", 1);
        approval.facts.task_status = Some(TaskStatus::WaitingForApproval);
        approval.facts.attention = Some(WorkspaceAttention::Approval);
        assert!(for_row(&approval, None, None).is_none());
        approval.facts.approval_id = Some("exact-receipt".into());
        let mut failed = row("Failed validation", 4);
        failed.facts.task_status = Some(TaskStatus::ReadyForReview);
        failed.facts.attention = Some(WorkspaceAttention::Validation);
        failed.facts.validation_status = Some(TaskValidationStatus::Failed);
        let mut review = row("Please accept", 7);
        review.facts.task_status = Some(TaskStatus::ReadyForReview);
        review.facts.attention = Some(WorkspaceAttention::Review);
        review.facts.validation_status = Some(TaskValidationStatus::Passed);
        let items = [&draft, &review, &failed, &approval]
            .into_iter()
            .filter_map(|row| for_row(row, None, None))
            .collect();
        let reasons: Vec<_> = ordered(items).iter().map(|item| item.reason).collect();
        assert_eq!(
            reasons,
            [
                Reason::Approval,
                Reason::ValidationFailed,
                Reason::VerifiedForReview,
                Reason::ReadyToStart
            ]
        );
        review.facts.task_accepted = true;
        assert!(for_row(&review, None, None).is_none());
    }
}
