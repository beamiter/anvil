//! Explicit project materials retained only for one reviewed request.
use crate::{identifier, ContextRef};
use serde::{Deserialize, Serialize};
pub const MAX_WORKSPACE_TEXT: usize = 65_536;
pub const MAX_WORKSPACE_UPLOAD: usize = 524_288;
pub const MAX_WORKSPACE_CHUNK: usize = 4_096;

/// Workspace identities are opaque source-qualified values. Native task and
/// CLI conversation IDs include JSON tuples and paths from the Workspace owner.
/// Preserve their exact bytes within that owner's metadata bounds.
pub fn workspace_conversation_id(value: &str) -> bool {
    workspace_source_value(value, 32_768)
}

fn workspace_source_value(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.contains('\0')
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMaterialSource {
    pub conversation: String,
    pub event_id: String,
    pub revision: String,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkspaceMaterialKind {
    Note,
    FileExcerpt,
    Diff,
    Log,
    ConversationExcerpt,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMaterial {
    pub id: String,
    pub label: String,
    pub kind: WorkspaceMaterialKind,
    pub text: String,
    pub source: Option<WorkspaceMaterialSource>,
    pub truncated: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceContextPacket {
    pub schema_version: u32,
    pub project_id: String,
    pub conversation: String,
    pub revision: u64,
    pub goal: String,
    pub completed: String,
    pub remaining: String,
    pub constraints: String,
    pub materials: Vec<WorkspaceMaterial>,
}
impl WorkspaceContextPacket {
    pub fn valid(&self) -> bool {
        let text_valid = |s: &str| {
            !s.chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        };
        let mut ids = std::collections::BTreeSet::new();
        let mut bytes =
            self.goal.len() + self.completed.len() + self.remaining.len() + self.constraints.len();
        if self.schema_version != 1
            || !identifier(&self.project_id)
            || !workspace_conversation_id(&self.conversation)
            || self.revision == 0
            || self.materials.len() > 16
            || ![
                &self.goal,
                &self.completed,
                &self.remaining,
                &self.constraints,
            ]
            .into_iter()
            .all(|s| text_valid(s))
        {
            return false;
        }
        for m in &self.materials {
            bytes = bytes
                .saturating_add(m.label.len())
                .saturating_add(m.text.len());
            if !identifier(&m.id)
                || !ids.insert(&m.id)
                || m.label.len() > 256
                || !text_valid(&m.label)
                || !text_valid(&m.text)
                || m.source.as_ref().is_some_and(|s| {
                    !workspace_conversation_id(&s.conversation)
                        || !workspace_source_value(&s.event_id, 512)
                        || !workspace_source_value(&s.revision, 256)
                })
            {
                return false;
            }
        }
        bytes <= MAX_WORKSPACE_TEXT
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceContextEvidence {
    pub context: ContextRef,
    pub review_id: String,
    pub digest: String,
    pub packet: WorkspaceContextPacket,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet() -> WorkspaceContextPacket {
        WorkspaceContextPacket {
            schema_version: 1,
            project_id: "alpha".into(),
            conversation: "conversation".into(),
            revision: 3,
            goal: String::new(),
            completed: String::new(),
            remaining: String::new(),
            constraints: String::new(),
            materials: vec![WorkspaceMaterial {
                id: "material".into(),
                label: String::new(),
                kind: WorkspaceMaterialKind::FileExcerpt,
                text: "x".repeat(MAX_WORKSPACE_TEXT),
                source: Some(WorkspaceMaterialSource {
                    conversation: "source".into(),
                    event_id: "event".into(),
                    revision: "revision".into(),
                }),
                truncated: false,
            }],
        }
    }
    #[test]
    fn exact_workspace_budget_preserves_unicode_and_rejects_ambiguous_sources() {
        let mut value = packet();
        assert!(value.valid());
        value.materials[0].text.push('x');
        assert!(!value.valid());
        value.materials[0].text = "中文".repeat(MAX_WORKSPACE_TEXT / 6);
        assert!(value.valid());
        value.materials.push(value.materials[0].clone());
        assert!(!value.valid());
        value.materials.pop();
        value.materials[0].source.as_mut().unwrap().revision.clear();
        assert!(!value.valid());
    }

    #[test]
    fn source_qualified_workspace_ids_preserve_exact_owner_metadata_bounds() {
        let conversation = r#"jterm:task:v1:["afbcb5f436224bb0a85287c320ef6967","aether:workspace-native","81928119-c4a7-4d65-9612-d9ff607a4a18"]"#;
        assert!(!identifier(conversation));
        let mut value = packet();
        value.conversation = conversation.into();
        let source = value.materials[0].source.as_mut().unwrap();
        source.conversation =
            r#"jterm:cli:v1:["Claude","host","/home/用户/Claude profile","native/session"]"#.into();
        source.event_id = "external:provider/message \"review\"".into();
        source.revision = "source revision / 中文".into();
        assert!(value.valid());
        assert_eq!(
            serde_json::from_str::<WorkspaceContextPacket>(&serde_json::to_string(&value).unwrap())
                .unwrap(),
            value
        );
        assert!(workspace_conversation_id(&"x".repeat(32_768)));
        assert!(!workspace_conversation_id(&"x".repeat(32_769)));
        assert!(!workspace_conversation_id("invalid\0source"));
        let source = value.materials[0].source.as_mut().unwrap();
        source.event_id = "e".repeat(512);
        source.revision = "r".repeat(256);
        assert!(value.valid());
        value.materials[0]
            .source
            .as_mut()
            .unwrap()
            .event_id
            .push('e');
        assert!(!value.valid());
        value.materials[0].source.as_mut().unwrap().event_id = "event\0bad".into();
        assert!(!value.valid());
        value.materials[0].source.as_mut().unwrap().event_id = "event".into();
        value.materials[0]
            .source
            .as_mut()
            .unwrap()
            .revision
            .push('r');
        assert!(!value.valid());
    }
}
