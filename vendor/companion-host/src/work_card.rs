//! User-visible Eva dialogue phases, shared by the native work cards.
pub use crate::provider_card::{
    connection_summary, mode_label, model_label, provider_summary, role_label, ProviderCard,
};

use companion_protocol::{
    valid_conversation_transfer_code, ContextRef, MemoryManagementEntry, MemoryManagementKind,
    MemoryManagementOrigin, MemoryScope, Reply, Request,
};
use std::time::{Duration, Instant};

pub struct MemoryManagementPage {
    pub context: ContextRef,
    pub scope: MemoryScope,
    pub entries: Vec<MemoryManagementEntry>,
    pub next_before_id: Option<i64>,
    pub paused: bool,
}

/// Consume either generation of the same context-scoped management page.
pub fn memory_management_page(reply: Reply) -> Option<MemoryManagementPage> {
    let (context, scope, entries, next_before_id, paused) = match reply {
        Reply::MemoryListWithMetadata {
            context,
            scope,
            entries,
            next_before_id,
            paused,
        } => (context, scope, entries, next_before_id, paused),
        Reply::MemoryList {
            context,
            scope,
            entries,
            next_before_id,
            paused,
        } => {
            let entries = entries
                .into_iter()
                .map(|entry| MemoryManagementEntry {
                    entry,
                    metadata: None,
                })
                .collect();
            (context, scope, entries, next_before_id, paused)
        }
        _ => return None,
    };
    Some(MemoryManagementPage {
        context,
        scope,
        entries,
        next_before_id,
        paused,
    })
}

/// Source and age for a reviewed row. Neither is used to grant model access.
pub fn memory_detail_lines(row: &MemoryManagementEntry) -> Vec<String> {
    let entry = &row.entry;
    let render_time = crate::history::local_time;
    let mut lines = vec![format!("Source · {}", entry.source_event_id)];
    if let Some(metadata) = &row.metadata {
        let origin = match metadata.origin {
            MemoryManagementOrigin::User => "User entry",
            MemoryManagementOrigin::EvaSuggestion => "Eva suggestion",
        };
        let kind = match metadata.kind {
            MemoryManagementKind::Note => "Note",
            MemoryManagementKind::Preference => "Preference",
            MemoryManagementKind::ProjectKnowledge => "Project knowledge",
            MemoryManagementKind::Experience => "Experience",
            MemoryManagementKind::Procedure => "Procedure",
        };
        lines.push(format!("{origin} · {kind}"));
        if !metadata.source_refs.is_empty() {
            lines.push(format!("Evidence · {}", metadata.source_refs.join(", ")));
        }
        lines.push(match metadata.updated_at {
            Some(timestamp) => format!("Last updated · {}", render_time(timestamp)),
            None => "Last update time unavailable".into(),
        });
    } else {
        lines.push(format!("Recorded · {}", render_time(entry.created_at)));
    }
    lines.push(match entry.expires_at {
        Some(timestamp) => format!("Expires · {}", render_time(timestamp)),
        None => "No expiration".into(),
    });
    lines
}

pub const FAILED_COMMAND_QUESTION: &str =
    "Explain why this command failed. Cite the reviewed output, say what is uncertain, and suggest the next step.";

/// Format the exact text that the user will review before sharing a failure.
pub fn failed_command_excerpt(command: &str, exit: i32, output: &str) -> String {
    const MAX_BYTES: usize = 4096;
    const COMMAND_BYTES: usize = 1024;
    const COMMAND_OMITTED: &str = "\n[Command shortened]";
    const OUTPUT_OMITTED: &str = "[Earlier output omitted]\n";
    let mut excerpt = format!("Failed command (exit {exit})\n");
    excerpt.push_str(&command[..command.floor_char_boundary(COMMAND_BYTES)]);
    if command.len() > COMMAND_BYTES {
        excerpt.push_str(COMMAND_OMITTED);
    }
    if !output.is_empty() {
        excerpt.push_str("\n\nOutput:\n");
        let available = MAX_BYTES - excerpt.len();
        if output.len() > available {
            excerpt.push_str(OUTPUT_OMITTED);
            let first = output.len() - (available - OUTPUT_OMITTED.len());
            excerpt.push_str(&output[output.ceil_char_boundary(first)..]);
        } else {
            excerpt.push_str(output);
        }
    }
    // Native text controls treat embedded NUL as a terminator.
    excerpt.retain(|character| character != '\0');
    excerpt
}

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
            "memory_paused" => (
                NeedsYou,
                "Memory is paused. Clear memory sources to continue without memory, or resume memory and send again.",
            ),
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

/// These failures allow a fresh, user-edited send under the current conversation.
pub fn editable_dialogue_failure(status: &str) -> bool {
    matches!(
        status,
        "provider_Timeout"
            | "provider_Connection"
            | "provider_Proxy"
            | "provider_Transport"
            | "provider_Server"
            | "provider_RateLimited"
            | "provider_RateLimit"
            | "provider_Busy"
            | "provider_Refused"
            | "provider_Refusal"
            | "provider_Incomplete"
            | "provider_Malformed"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_memory_pages_keep_scope_and_do_not_invent_last_update() {
        let scope = MemoryScope::Project("repo".into());
        let entry = companion_protocol::MemoryEntry {
            id: 1,
            scope: scope.clone(),
            key: "checks".into(),
            value: "fast first".into(),
            source_event_id: "review-1".into(),
            consent_status: "confirmed".into(),
            revision: 2,
            created_at: 1_700_000_000_000,
            expires_at: Some(1_700_000_600_000),
        };
        let context = ContextRef {
            host_id: "gtk".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("repo".into()),
            revision: 3,
        };
        let page = memory_management_page(Reply::MemoryList {
            context: context.clone(),
            scope: scope.clone(),
            entries: vec![entry.clone()],
            next_before_id: Some(1),
            paused: true,
        })
        .unwrap();
        assert_eq!(
            (page.context, page.scope, page.next_before_id, page.paused),
            (context, scope, Some(1), true)
        );
        let row = &page.entries[0];
        assert_eq!(row.entry, entry);
        let legacy = memory_detail_lines(row);
        assert!(legacy.iter().any(|line| line.starts_with("Recorded · ")));
        assert!(!legacy.iter().any(|line| line.starts_with("Last updated")));
        let mut row = row.clone();
        row.metadata = Some(companion_protocol::MemoryManagementMetadata {
            kind: MemoryManagementKind::Preference,
            origin: MemoryManagementOrigin::EvaSuggestion,
            source_refs: vec!["evt:confirmed".into()],
            updated_at: Some(1_700_000_300_000),
        });
        let details = memory_detail_lines(&row);
        assert!(details.contains(&"Eva suggestion · Preference".to_owned()));
        assert!(details.contains(&format!(
            "Last updated · {}",
            crate::history::local_time(1_700_000_300_000)
        )));
    }

    #[test]
    fn failed_command_review_preserves_small_output_and_bounds_utf8_tail() {
        assert_eq!(
            failed_command_excerpt("build", 2, "ошибка\n"),
            "Failed command (exit 2)\nbuild\n\nOutput:\nошибка\n"
        );
        let command = format!("build {}", "界".repeat(500));
        let old = "before the error";
        let output = format!("{old}\n{}终止\n", "文".repeat(2000));
        let excerpt = failed_command_excerpt(&command, 2, &output);
        assert!(excerpt.len() <= 4096);
        assert!(excerpt.starts_with("Failed command (exit 2)\nbuild 界"));
        assert!(excerpt.contains("[Command shortened]\n\nOutput:\n[Earlier output omitted]\n"));
        assert!(!excerpt.contains(old));
        assert!(excerpt.ends_with("终止\n"));
        assert!(!failed_command_excerpt("set\0up", 1, "oops\0").contains('\0'));
    }

    #[test]
    fn paused_memory_explains_both_explicit_user_options_without_staying_pending() {
        let paused = DialogueStatus::from_wire("memory_paused");
        assert_eq!(paused.state, DialogueState::NeedsYou);
        assert_eq!(paused.text, "Memory is paused. Clear memory sources to continue without memory, or resume memory and send again.");
        assert!(!paused.pending());
        assert_eq!(
            DialogueStatus::from_wire("provider_Disabled").state,
            DialogueState::Offline
        );
        assert_eq!(
            DialogueStatus::from_wire("unexpected_internal_code").state,
            DialogueState::Unavailable
        );
    }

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
