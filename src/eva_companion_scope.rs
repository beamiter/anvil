//! Pure management authority guards, shared by native callbacks and offscreen tests.
use super::host::{ContextRef, MemoryChange, MemoryManagementKind, MemoryReview, MemoryScope};
pub fn same_origin(a: &ContextRef, b: &ContextRef) -> bool {
    a.host_id == b.host_id
        && a.pane_id == b.pane_id
        && a.task_id == b.task_id
        && a.project_id == b.project_id
}

pub fn may_resume_after_reconnect(
    retained_pane: &str,
    focused_pane: Option<&str>,
    window_active: bool,
) -> bool {
    !window_active || focused_pane.is_none_or(|pane| pane == retained_pane)
}
pub fn accepts_review(
    current: Option<&ContextRef>,
    requested: Option<&(ContextRef, MemoryScope)>,
    origin: &ContextRef,
    scope: &MemoryScope,
) -> bool {
    current == Some(origin) && requested.is_some_and(|(c, s)| c == origin && s == scope)
}
pub fn accepts_typed_memory_review(
    current: Option<&ContextRef>,
    requested: Option<&(ContextRef, MemoryChange, MemoryManagementKind)>,
    origin: &ContextRef,
    kind: MemoryManagementKind,
    review: &MemoryReview,
) -> bool {
    current == Some(origin)
        && requested.is_some_and(|(context, change, expected_kind)| {
            context == origin && change == &review.change && *expected_kind == kind
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    fn context() -> ContextRef {
        ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: Some("active".into()),
            project_id: None,
            revision: 3,
        }
    }
    #[test]
    fn typed_memory_receipt_requires_the_exact_requested_kind_change_and_context() {
        let c = context();
        let kind = MemoryManagementKind::ProjectKnowledge;
        let change = MemoryChange::Put {
            scope: MemoryScope::Project("project".into()),
            key: "architecture".into(),
            value: "Reviewed project decision".into(),
            source_event_id: "user-review".into(),
            expected_revision: Some(3),
            expires_at: None,
        };
        let pending = (c.clone(), change.clone(), kind);
        let mut review = MemoryReview {
            id: 1,
            digest: "a".repeat(64),
            generation: 1,
            change,
            target: None,
        };
        assert!(accepts_typed_memory_review(
            Some(&c),
            Some(&pending),
            &c,
            kind,
            &review
        ));
        assert!(!accepts_typed_memory_review(
            Some(&c),
            Some(&pending),
            &c,
            MemoryManagementKind::Procedure,
            &review
        ));
        assert!(!accepts_typed_memory_review(
            Some(&c),
            None,
            &c,
            kind,
            &review
        ));
        let mut changed = c.clone();
        changed.revision += 1;
        assert!(!accepts_typed_memory_review(
            Some(&changed),
            Some(&pending),
            &c,
            kind,
            &review
        ));
        if let MemoryChange::Put {
            scope,
            value,
            expected_revision,
            ..
        } = &mut review.change
        {
            *scope = MemoryScope::Project("other-project".into());
            *value = "Different body".into();
            *expected_revision = None;
        }
        assert!(!accepts_typed_memory_review(
            Some(&c),
            Some(&pending),
            &c,
            kind,
            &review
        ));
    }
    #[test]
    fn reconnect_keeps_last_scope_in_background_but_defers_to_active_pane_choice() {
        assert!(may_resume_after_reconnect("pane-a", None, false));
        assert!(may_resume_after_reconnect("pane-a", Some("pane-b"), false));
        assert!(may_resume_after_reconnect("pane-a", None, true));
        assert!(may_resume_after_reconnect("pane-a", Some("pane-a"), true));
        assert!(!may_resume_after_reconnect("pane-a", Some("pane-b"), true));
        assert!(!may_resume_after_reconnect(
            "pane-a",
            Some("remote-unavailable"),
            true
        ));
    }
    #[test]
    fn archived_management_never_requires_adopting_target() {
        let c = context();
        let target = MemoryScope::Task("archived-other-host".into());
        let request = (c.clone(), target.clone());
        assert!(accepts_review(Some(&c), Some(&request), &c, &target));
        assert_eq!(c.task_id.as_deref(), Some("active"));
        assert!(!accepts_review(
            Some(&c),
            Some(&request),
            &c,
            &MemoryScope::Global
        ));
    }
    #[test]
    fn changed_pane_project_revision_and_host_invalidate_review() {
        let c = context();
        let scope = MemoryScope::Project("archived".into());
        let request = (c.clone(), scope.clone());
        for changed in 0..5 {
            let mut other = c.clone();
            match changed {
                0 => other.pane_id = "other".into(),
                1 => other.project_id = Some("new".into()),
                2 => other.revision += 1,
                3 => other.host_id = "other".into(),
                _ => other.task_id = None,
            };
            assert!(!accepts_review(Some(&other), Some(&request), &c, &scope));
            if changed != 2 {
                assert!(!same_origin(&other, &c));
            }
        }
        assert!(!accepts_review(None, Some(&request), &c, &scope));
        assert!(!accepts_review(Some(&c), None, &c, &scope));
    }
}
