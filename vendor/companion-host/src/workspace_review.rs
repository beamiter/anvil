//! The client half of a single reviewed Workspace materials request.
//! The frontend must validate the live Workspace owner before opening the
//! review and again before submitting the same packet.
use companion_protocol::{
    ContextRef, Reply, Request, WorkspaceContextPacket, MAX_WORKSPACE_CHUNK, MAX_WORKSPACE_UPLOAD,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(60);

enum Phase {
    Upload { index: u32, sent: usize },
    Review,
    Ready { review_id: String },
}

pub struct Review {
    packet: WorkspaceContextPacket,
    context: ContextRef,
    packet_id: String,
    digest: String,
    wire: String,
    phase: Phase,
    deadline: Instant,
}

#[derive(Serialize)]
pub struct View {
    pub packet_id: String,
    pub ready: bool,
    pub revision: String,
    pub packet: WorkspaceContextPacket,
}

impl Review {
    pub fn begin(
        packet: WorkspaceContextPacket,
        context: ContextRef,
        now: Instant,
    ) -> Result<(Self, Request), String> {
        if !packet.valid() {
            return Err("Workspace did not provide a valid saved materials packet.".into());
        }
        if context.project_id.as_deref() != Some(packet.project_id.as_str()) {
            return Err("The active Eva project changed. Review the materials again.".into());
        }
        let wire = serde_json::to_string(&packet)
            .map_err(|_| "Workspace materials could not be serialized.")?;
        if wire.len() > MAX_WORKSPACE_UPLOAD {
            return Err("The exact Workspace materials exceed the review limit.".into());
        }
        let digest = format!("{:x}", Sha256::digest(wire.as_bytes()));
        let packet_id = uuid::Uuid::new_v4().to_string();
        let request = Request::WorkspaceContextBegin {
            context: context.clone(),
            packet_id: packet_id.clone(),
            conversation: packet.conversation.clone(),
            revision: packet.revision,
            bytes: wire.len(),
            digest: digest.clone(),
        };
        Ok((
            Self {
                packet,
                context,
                packet_id,
                digest,
                wire,
                phase: Phase::Upload { index: 0, sent: 0 },
                deadline: now + LIFETIME,
            },
            request,
        ))
    }

    pub fn context(&self) -> &ContextRef {
        &self.context
    }

    pub fn packet(&self) -> &WorkspaceContextPacket {
        &self.packet
    }

    pub fn packet_id(&self) -> &str {
        &self.packet_id
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn matches(&self, context: &ContextRef, packet_id: &str) -> bool {
        self.context == *context && self.packet_id == packet_id
    }

    pub fn ready(&self, context: &ContextRef, packet_id: &str, now: Instant) -> bool {
        self.matches(context, packet_id)
            && now < self.deadline
            && matches!(self.phase, Phase::Ready { .. })
    }

    pub fn view(&self) -> View {
        View {
            packet_id: self.packet_id.clone(),
            ready: self.ready(&self.context, &self.packet_id, Instant::now()),
            revision: self.packet.revision.to_string(),
            packet: self.packet.clone(),
        }
    }

    pub fn cancel(self) -> Request {
        Request::WorkspaceContextCancel {
            context: self.context,
            packet_id: self.packet_id,
        }
    }

    pub fn advance(&mut self, reply: Reply) -> Result<Option<Request>, &'static str> {
        const MISMATCH: &str = "Eva returned a different materials review. Review again.";
        match reply {
            Reply::WorkspaceContextProgress {
                context,
                packet_id,
                next_index,
                received_bytes,
            } if self.matches(&context, &packet_id) => {
                let Phase::Upload { index, sent } = self.phase else {
                    return Err(MISMATCH);
                };
                if next_index != index || received_bytes != sent {
                    return Err(MISMATCH);
                }
                if sent == self.wire.len() {
                    self.phase = Phase::Review;
                    return Ok(Some(Request::WorkspaceContextReview { context, packet_id }));
                }
                let mut end = (sent + MAX_WORKSPACE_CHUNK).min(self.wire.len());
                while !self.wire.is_char_boundary(end) {
                    end -= 1;
                }
                let text = self.wire[sent..end].to_owned();
                self.phase = Phase::Upload {
                    index: index + 1,
                    sent: end,
                };
                Ok(Some(Request::WorkspaceContextChunk {
                    context,
                    packet_id,
                    index,
                    text,
                }))
            }
            Reply::WorkspaceContextReview {
                context,
                packet_id,
                conversation,
                revision,
                review_id,
                digest,
                material_count,
                text_bytes,
            } if self.matches(&context, &packet_id) => {
                let packet = &self.packet;
                if !matches!(self.phase, Phase::Review)
                    || conversation != packet.conversation
                    || revision != packet.revision
                    || digest != self.digest
                    || material_count != packet.materials.len()
                    || text_bytes != visible_bytes(packet)
                {
                    return Err(MISMATCH);
                }
                self.wire = String::new();
                self.phase = Phase::Ready { review_id };
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub fn submit(self, turn_id: String, text: String) -> Result<Request, String> {
        if Instant::now() >= self.deadline {
            return Err("The Workspace materials review expired.".into());
        }
        if text.trim().is_empty() || text.len() > 8192 {
            return Err("Enter a question of at most 8192 UTF-8 bytes.".into());
        }
        let Phase::Ready { review_id } = self.phase else {
            return Err("Wait for Eva to confirm the materials before sending.".into());
        };
        Ok(Request::DialogueStartWorkspace {
            turn_id,
            context: self.context,
            text,
            packet_id: self.packet_id,
            review_id,
            digest: self.digest,
        })
    }
}

fn visible_bytes(packet: &WorkspaceContextPacket) -> usize {
    packet.goal.len()
        + packet.completed.len()
        + packet.remaining.len()
        + packet.constraints.len()
        + packet
            .materials
            .iter()
            .map(|material| material.label.len() + material.text.len())
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(now: Instant) -> Review {
        let packet = WorkspaceContextPacket {
            schema_version: 1,
            project_id: "mission:demo".into(),
            conversation: r#"jterm:task:v1:["owner","desktop","run"]"#.into(),
            revision: 4,
            goal: format!("{}中", "a中".repeat(3000)),
            completed: String::new(),
            remaining: String::new(),
            constraints: String::new(),
            materials: Vec::new(),
        };
        let context = ContextRef {
            host_id: "host".into(),
            pane_id: "pane".into(),
            task_id: None,
            project_id: Some("mission:demo".into()),
            revision: 2,
        };
        let (review, request) = Review::begin(packet, context, now).unwrap();
        assert!(
            matches!(request, Request::WorkspaceContextBegin { bytes, .. } if bytes == review.wire.len())
        );
        review
    }

    fn progress(review: &Review, index: u32, bytes: usize) -> Reply {
        Reply::WorkspaceContextProgress {
            context: review.context.clone(),
            packet_id: review.packet_id.clone(),
            next_index: index,
            received_bytes: bytes,
        }
    }

    fn approval(review: &Review, digest: String) -> Reply {
        Reply::WorkspaceContextReview {
            context: review.context.clone(),
            packet_id: review.packet_id.clone(),
            conversation: review.packet.conversation.clone(),
            revision: review.packet.revision,
            review_id: "exact-review".into(),
            digest,
            material_count: review.packet.materials.len(),
            text_bytes: visible_bytes(&review.packet),
        }
    }

    #[test]
    fn sends_exact_utf8_in_acknowledged_chunks_before_accepting_a_review() {
        let now = Instant::now();
        let mut review = begin(now);
        let mut wire = String::new();
        let mut index = 0;
        loop {
            let ack = progress(&review, index, wire.len());
            match review.advance(ack).unwrap().unwrap() {
                Request::WorkspaceContextChunk {
                    index: sent, text, ..
                } => {
                    assert_eq!(sent, index);
                    assert!(!text.is_empty() && text.len() <= MAX_WORKSPACE_CHUNK);
                    wire.push_str(&text);
                    index += 1;
                }
                Request::WorkspaceContextReview { .. } => break,
                _ => panic!("unexpected request during materials upload"),
            }
        }
        assert_eq!(wire, serde_json::to_string(&review.packet).unwrap());
        assert!(!review.ready(&review.context, &review.packet_id, now));
        assert!(review
            .advance(approval(&review, "stale-digest".into()))
            .is_err());
        assert!(!review.ready(&review.context, &review.packet_id, now));
        let digest = format!("{:x}", Sha256::digest(wire.as_bytes()));
        assert!(review
            .advance(approval(&review, digest.clone()))
            .unwrap()
            .is_none());
        assert!(review.ready(&review.context, &review.packet_id, now));
        assert!(!review.ready(&review.context, &review.packet_id, now + LIFETIME));
        assert!(matches!(
            review.submit("turn".into(), "question".into()).unwrap(),
            Request::DialogueStartWorkspace { review_id, digest: sent, .. }
                if review_id == "exact-review" && sent == digest
        ));
    }

    #[test]
    fn stale_packet_progress_does_not_advance_current_upload() {
        let mut review = begin(Instant::now());
        let Reply::WorkspaceContextProgress { context, .. } = progress(&review, 0, 0) else {
            unreachable!();
        };
        assert!(review
            .advance(Reply::WorkspaceContextProgress {
                context,
                packet_id: "previous".into(),
                next_index: 2,
                received_bytes: 80,
            })
            .unwrap()
            .is_none());
        assert!(review.advance(progress(&review, 1, 10)).is_err());
        assert!(matches!(
            review.advance(progress(&review, 0, 0)).unwrap(),
            Some(Request::WorkspaceContextChunk { index: 0, .. })
        ));
    }
}
