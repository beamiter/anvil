//! User-visible Eva dialogue phases, shared by the native work cards.
pub use crate::provider_card::{
    connection_summary, mode_label, model_label, provider_summary, role_label, ProviderCard,
};

use companion_protocol::{valid_conversation_transfer_code, ContextRef, Reply, Request};
use std::time::{Duration, Instant};

/// Native renderers keep reply prose and display-only fenced code separate.
pub enum ReplyPart<'a> {
    Text(&'a str),
    Code(&'a str),
}

/// Preserve unmatched fences as prose and remove only the last code line break.
pub fn reply_parts(reply: &str) -> Vec<ReplyPart<'_>> {
    let mut result = Vec::new();
    let mut text_start = 0;
    let mut code_start = None;
    let mut index = 0;
    for line in reply.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some((open, start)) = code_start {
            if trimmed == "```" {
                if text_start < open {
                    result.push(ReplyPart::Text(&reply[text_start..open]));
                }
                let code = &reply[start..index];
                let code = code
                    .strip_suffix("\r\n")
                    .or_else(|| code.strip_suffix('\n'))
                    .unwrap_or(code);
                result.push(ReplyPart::Code(code));
                text_start = index + line.len();
                code_start = None;
            }
        } else if trimmed.starts_with("```") && !trimmed[3..].contains('`') {
            code_start = Some((index, index + line.len()));
        }
        index += line.len();
    }
    if text_start < reply.len() {
        result.push(ReplyPart::Text(&reply[text_start..]));
    }
    result
}

#[derive(Default)]
pub struct ConversationTransferView {
    outgoing: Option<(String, Instant)>,
    incoming: String,
    status: &'static str,
}

impl ConversationTransferView {
    pub fn observe(&mut self, reply: Reply, current: Option<&ContextRef>) -> bool {
        let Reply::ConversationTransfer {
            context,
            status,
            code,
        } = reply
        else {
            return false;
        };
        if current != Some(&context) {
            return false;
        }
        self.outgoing = code
            .filter(|code| status == "exported" && valid_conversation_transfer_code(code))
            .map(|code| (code, Instant::now() + Duration::from_secs(5 * 60)));
        self.status = match status.as_str() {
            "exported" => "The code is valid for five minutes and can be used once.",
            "imported" => "Eva can continue this conversation here.",
            "moved" => "This conversation continued in another window.",
            "revoked" => "The code is no longer active.",
            "transfer_busy" => "Wait until the current reply finishes.",
            "transfer_no_conversation" => "Start a conversation before creating a code.",
            "transfer_already_here" => "This conversation is already here.",
            "transfer_destination_has_history" => {
                "Start a new conversation here before entering the code."
            }
            "transfer_limit" => "Too many active codes. Try again in a few minutes.",
            _ => "This code is unavailable for the current workspace.",
        };
        matches!(status.as_str(), "moved" | "imported")
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn code(&self) -> Option<&str> {
        self.outgoing
            .as_ref()
            .filter(|(_, expires)| *expires > Instant::now())
            .map(|(code, _)| code.as_str())
    }

    pub fn input(&self) -> &str {
        &self.incoming
    }

    pub fn set_input(&mut self, input: &str) {
        self.incoming = input.chars().take(128).collect();
    }

    pub fn can_import(&self) -> bool {
        valid_conversation_transfer_code(self.incoming.trim())
    }

    pub fn import(&mut self, context: ContextRef) -> Option<Request> {
        if !self.can_import() {
            return None;
        }
        let input = std::mem::take(&mut self.incoming);
        Some(Request::ConversationTransferImport {
            context,
            code: input.trim().to_owned(),
        })
    }

    pub fn status(&self) -> &'static str {
        self.status
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogueState {
    Offline,
    Ready,
    Preparing,
    WaitingProvider,
    UsingTool,
    ReplyAvailable,
    NeedsYou,
    Cancelled,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogueStatus {
    pub state: DialogueState,
    pub text: &'static str,
}

impl DialogueStatus {
    pub const fn new(state: DialogueState, text: &'static str) -> Self {
        Self { state, text }
    }

    pub const READY: Self = Self::new(DialogueState::Ready, "Ask Eva");
    pub const PREPARING: Self = Self::new(DialogueState::Preparing, "Preparing your message…");

    pub fn from_wire(status: &str) -> Self {
        use DialogueState::*;
        let (state, text) = match status {
            "offline" | "provider_Disabled" => (Offline, "Local companion mode"),
            "generating" | "waiting_provider" => (WaitingProvider, "Waiting for a reply…"),
            "using_tool_get_task_status" => (UsingTool, "Checking the current task…"),
            "using_tool_search_memory" => (UsingTool, "Searching approved memories…"),
            "using_tool_list_goals" => (UsingTool, "Checking watched tasks…"),
            "using_tool" => (UsingTool, "Checking available facts…"),
            "generated" => (ReplyAvailable, "Reply ready"),
            "generated_for_previous_context" => {
                (ReplyAvailable, "Reply ready for the earlier conversation")
            }
            "cancelled" | "provider_Cancelled" => (Cancelled, "Reply stopped"),
            "stale_context" => (
                NeedsYou,
                "The workspace changed. Review the sources and send again.",
            ),
            "selection_review_required" => {
                (NeedsYou, "Review the selected text again before sending.")
            }
            "provider_RoleUnavailable" => (NeedsYou, "That model choice is unavailable."),
            "provider_CredentialMissing" => (Offline, "No cloud credential is configured."),
            "provider_CredentialUnsafe" => (
                NeedsYou,
                "Check the credential file’s owner and permissions.",
            ),
            "provider_CredentialUnavailable" => {
                (Unavailable, "The credential store is unavailable.")
            }
            "provider_Authentication" => (NeedsYou, "The provider rejected the credential."),
            "provider_Permission" => (
                NeedsYou,
                "The provider denied access to this project or model.",
            ),
            "provider_InsufficientQuota" => {
                (NeedsYou, "The provider account has insufficient quota.")
            }
            "provider_Budget" | "provider_BudgetExceeded" => {
                (NeedsYou, "Eva reached its local cloud spending limit.")
            }
            "provider_ModelUnavailable" => (NeedsYou, "The configured model is unavailable."),
            "provider_UnsupportedCapability" => (
                NeedsYou,
                "The model does not support the required reply format.",
            ),
            "provider_Proxy" => (
                Unavailable,
                "Eva could not reach the provider through the proxy.",
            ),
            "provider_Connection" => (Unavailable, "Eva could not connect to the provider."),
            "provider_Timeout" => (Unavailable, "The provider timed out. You can try again."),
            "provider_Server" => (
                Unavailable,
                "The provider reported an error. You can try again.",
            ),
            "provider_RateLimited" | "provider_RateLimit" => (
                Unavailable,
                "The provider is limiting requests. Try again later.",
            ),
            "provider_Refused" | "provider_Refusal" => {
                (Unavailable, "The provider declined to answer.")
            }
            "provider_Incomplete" => (
                Unavailable,
                "The provider stopped before completing a reply.",
            ),
            "provider_Busy" => (
                Unavailable,
                "Eva is finishing another request. Try again shortly.",
            ),
            "provider_TooLarge" => (
                NeedsYou,
                "The message is too large. Shorten it and send again.",
            ),
            "desktop_locked_or_unknown" => {
                (Unavailable, "Unlock the desktop to continue with Eva.")
            }
            "eva_voice_route_active_or_recovery_blocked" => (
                Unavailable,
                "Finish the voice conversation before sending a message.",
            ),
            _ => (Unavailable, "Eva could not complete this reply."),
        };
        Self::new(state, text)
    }

    pub fn pending(self) -> bool {
        matches!(
            self.state,
            DialogueState::Preparing | DialogueState::WaitingProvider | DialogueState::UsingTool
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_provider_progress_failures_and_terminal_states() {
        assert!(DialogueStatus::PREPARING.pending());
        assert!(DialogueStatus::from_wire("generating").pending());
        assert!(DialogueStatus::from_wire("using_tool_search_memory").pending());
        assert!(!DialogueStatus::from_wire("generated").pending());
        assert_eq!(
            DialogueStatus::from_wire("provider_Cancelled").state,
            DialogueState::Cancelled
        );
        assert_ne!(
            DialogueStatus::from_wire("provider_Authentication").text,
            DialogueStatus::from_wire("provider_Timeout").text
        );
        assert!(!DialogueStatus::from_wire("unexpected_internal_code")
            .text
            .contains("internal"));
    }
}

#[cfg(test)]
mod reply_tests {
    use super::{reply_parts, ReplyPart};

    #[test]
    fn complete_code_blocks_keep_literal_copy_and_incomplete_blocks_stay_readable() {
        let reply = "Check this:\n```sh\nprintf '<safe>'\n```\nThen:\n```rust\nfn unfinished() {";
        let parts = reply_parts(reply);
        assert!(matches!(
            parts.as_slice(),
            [
                ReplyPart::Text("Check this:\n"),
                ReplyPart::Code("printf '<safe>'"),
                ReplyPart::Text("Then:\n```rust\nfn unfinished() {")
            ]
        ));
    }
}
