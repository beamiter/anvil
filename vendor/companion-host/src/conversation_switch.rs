//! A project switch may return to a live native terminal. It never moves
//! dialogue, consent or memory access into the new terminal.
use companion_protocol::{identifier, valid_context, ContextRef};
use std::time::{Duration, Instant};

const RETURN_WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct ProjectConversationSwitch {
    current: Option<ContextRef>,
    acknowledged: Option<String>,
    previous_project: Option<Confirmed>,
    offer: Option<Confirmed>,
    returning: Option<Returning>,
    status: Option<Status>,
}

#[derive(Clone)]
struct Confirmed {
    context: ContextRef,
    conversation: String,
}

struct Returning {
    origin: Confirmed,
    deadline: Instant,
}

#[derive(Clone, Copy)]
enum Status {
    Pending,
    Continued,
    Unavailable,
}

impl ProjectConversationSwitch {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Bind offers to the observed native scope, including its current revision.
    pub fn observe_context(&mut self, context: Option<&ContextRef>) {
        if self.current.as_ref() == context {
            return;
        }
        let previous_context = self.current.take();
        let same_project =
            previous_context
                .as_ref()
                .zip(context)
                .is_some_and(|(previous, next)| {
                    previous.host_id == next.host_id && previous.project_id == next.project_id
                });
        if let Some(context) = previous_context.filter(|ctx| ctx.project_id.is_some()) {
            if let Some(conversation) = self.acknowledged.take() {
                self.previous_project = Some(Confirmed {
                    context,
                    conversation,
                });
            }
        }
        self.acknowledged = None;
        self.current = context.filter(|ctx| valid_context(ctx)).cloned();
        let previous_offer = self.offer.take();

        let current = self.current.as_ref();
        if let Some(pending) = &self.returning {
            let origin = &pending.origin.context;
            if current.is_some_and(|ctx| {
                ctx.host_id != origin.host_id
                    || (ctx.project_id.is_some() && !same_binding(ctx, origin))
            }) {
                self.unavailable();
            }
            return;
        }

        self.status = None;
        if same_project {
            self.offer = previous_offer;
            return;
        }
        if let (Some(current), Some(previous)) = (current, &self.previous_project) {
            if current.host_id == previous.context.host_id
                && current.project_id.is_some()
                && current.project_id != previous.context.project_id
            {
                self.offer = Some(previous.clone());
            }
        }
    }

    /// Accept only a daemon acknowledgement of the newly observed exact scope.
    pub fn acknowledge(&mut self, context: &ContextRef, conversation: &str) {
        self.expire(Instant::now());
        if self.current.as_ref() != Some(context) || !identifier(conversation) {
            return;
        }
        self.acknowledged = Some(conversation.to_owned());
        if self
            .returning
            .as_ref()
            .is_some_and(|pending| same_binding(&pending.origin.context, context))
        {
            let origin = self.returning.take().expect("checked above").origin;
            self.status = Some(if origin.conversation == conversation {
                Status::Continued
            } else {
                Status::Unavailable
            });
        }
    }

    pub fn previous(&self, current: &ContextRef) -> Option<&ContextRef> {
        self.offer
            .as_ref()
            .filter(|_| self.current.as_ref() == Some(current))
            .map(|origin| &origin.context)
    }

    /// Return the origin for native navigation. A fresh acknowledgement is still
    /// required after the application observes the origin as the current pane.
    pub fn begin_return(&mut self, current: &ContextRef) -> Option<ContextRef> {
        self.previous(current)?;
        let origin = self.offer.take()?;
        let origin_context = origin.context.clone();
        self.returning = Some(Returning {
            origin,
            deadline: Instant::now() + RETURN_WAIT,
        });
        self.status = Some(Status::Pending);
        Some(origin_context)
    }

    /// Report navigation failure only for an outstanding user request.
    pub fn unavailable(&mut self) {
        if self.returning.take().is_some() {
            self.status = Some(Status::Unavailable);
        }
    }

    pub fn return_deadline(&self) -> Option<Instant> {
        self.returning.as_ref().map(|pending| pending.deadline)
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        if self.return_deadline().is_none_or(|deadline| now < deadline) {
            return false;
        }
        self.unavailable();
        true
    }

    /// Consume the choice so the caller can explicitly start in the new scope.
    pub fn start_here(&mut self, current: &ContextRef) -> bool {
        if self.previous(current).is_none() {
            return false;
        }
        self.offer = None;
        true
    }

    pub fn status(&self) -> Option<&'static str> {
        self.status.map(|status| match status {
            Status::Pending => "Checking the original Eva conversation…",
            Status::Continued => {
                "Original Eva conversation selected. Review the sources before sending."
            }
            Status::Unavailable => "The original Eva conversation is no longer available here.",
        })
    }
}

/// A new revision observes the same native binding. Pane, task and project are
/// part of the identity, so a second terminal with the same title cannot match.
fn same_binding(first: &ContextRef, next: &ContextRef) -> bool {
    first.host_id == next.host_id
        && first.pane_id == next.pane_id
        && first.task_id == next.task_id
        && first.project_id == next.project_id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(pane: &str, project: &str, revision: u64) -> ContextRef {
        ContextRef {
            host_id: "terminal".into(),
            pane_id: pane.into(),
            task_id: Some(format!("{pane}.task")),
            project_id: Some(project.into()),
            revision,
        }
    }

    #[test]
    fn returning_waits_for_exact_origin_after_native_navigation() {
        let source = scope("pane-a", "a", 1);
        let current = scope("pane-b", "b", 2);
        let revisited = scope("pane-a", "a", 3);
        let mut view = ProjectConversationSwitch::default();
        view.observe_context(Some(&source));
        view.acknowledge(&source, "conversation-a");
        view.observe_context(Some(&current));
        view.acknowledge(&current, "conversation-b");
        assert_eq!(view.begin_return(&source), None);
        assert_eq!(view.begin_return(&current), Some(source.clone()));
        assert!(view.previous(&current).is_none());
        view.acknowledge(&source, "conversation-a");
        view.observe_context(Some(&revisited));
        view.acknowledge(&source, "conversation-a");
        assert!(matches!(view.status, Some(Status::Pending)));
        view.acknowledge(&revisited, "conversation-a");
        assert!(matches!(view.status, Some(Status::Continued)));
        assert!(view.previous(&revisited).is_none());
    }

    #[test]
    fn rebound_or_expired_conversation_cannot_be_claimed() {
        let source = scope("pane-a", "a", 1);
        let current = scope("pane-b", "b", 2);
        let rebound = scope("pane-a", "c", 3);
        let revisited = scope("pane-a", "a", 4);
        for next in [&rebound, &revisited] {
            let mut view = ProjectConversationSwitch::default();
            view.observe_context(Some(&source));
            view.acknowledge(&source, "conversation-a");
            view.observe_context(Some(&current));
            assert!(view.begin_return(&current).is_some());
            view.observe_context(Some(next));
            view.acknowledge(next, "another-conversation");
            assert!(matches!(view.status, Some(Status::Unavailable)));
        }
    }

    #[test]
    fn new_scope_choice_is_explicit_and_withdrawal_clears_the_origin() {
        let source = scope("pane-a", "a", 1);
        let current = scope("pane-b", "b", 2);
        let mut view = ProjectConversationSwitch::default();
        view.observe_context(Some(&source));
        view.acknowledge(&source, "conversation-a");
        view.observe_context(None);
        view.observe_context(Some(&current));
        assert_eq!(view.previous(&current), Some(&source));
        assert!(!view.start_here(&source));
        assert!(view.start_here(&current));
        assert!(!view.start_here(&current));
        view.clear();
        view.observe_context(Some(&current));
        assert!(view.previous(&current).is_none());
    }

    #[test]
    fn navigation_times_out_without_a_new_exact_acknowledgement() {
        let source = scope("pane-a", "a", 1);
        let current = scope("pane-b", "b", 2);
        let revisited = scope("pane-a", "a", 3);
        let mut view = ProjectConversationSwitch::default();
        view.observe_context(Some(&source));
        view.acknowledge(&source, "conversation-a");
        view.observe_context(Some(&current));
        assert!(view.begin_return(&current).is_some());
        view.observe_context(None);
        view.observe_context(Some(&revisited));
        assert!(view.expire(view.return_deadline().unwrap()));
        view.acknowledge(&revisited, "conversation-a");
        assert!(matches!(view.status, Some(Status::Unavailable)));
    }

    #[test]
    fn project_switch_offer_follows_native_revisions_once() {
        let source = scope("pane-a", "a", 1);
        let current = scope("pane-b", "b", 2);
        let revised = scope("pane-b", "b", 3);
        let after_start = scope("pane-b", "b", 4);
        let mut view = ProjectConversationSwitch::default();
        view.observe_context(Some(&source));
        view.acknowledge(&source, "conversation-a");
        view.observe_context(Some(&current));
        view.acknowledge(&current, "conversation-b");
        view.observe_context(Some(&revised));
        assert!(view.previous(&current).is_none());
        assert_eq!(view.previous(&revised), Some(&source));
        assert!(view.start_here(&revised));
        view.observe_context(Some(&after_start));
        assert!(view.previous(&after_start).is_none());
    }
}
