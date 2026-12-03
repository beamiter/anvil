//! One explicitly reviewed saved Workspace packet in the native Eva card.
use super::{gtk, host, work_wake, State};
use gtk::prelude::*;
use jterm_core::agent_workspace::{
    ConversationId, MaterialKind, WorkspaceClient, WorkspaceCommand, WorkspaceContext,
    WorkspaceEvent, WorkspaceReply,
};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq)]
struct Source {
    id: ConversationId,
    revision: u64,
    project: String,
    project_revision: u64,
    cwd: String,
    incarnation: String,
    packet: host::WorkspaceContextPacket,
}

struct Pending {
    generation: u64,
    receiver: mpsc::Receiver<Result<Source, String>>,
    submitting: Option<String>,
}

#[derive(Default)]
pub(super) struct Materials {
    generation: u64,
    scope: Option<host::ContextRef>,
    selection: Option<Rc<dyn Fn() -> bool>>,
    pending: Option<Pending>,
    source: Option<Source>,
    review: Option<host::workspace_review::Review>,
    question: Option<String>,
    pub status: String,
}

pub(super) struct Submitted {
    pub id: String,
    pub context: host::ContextRef,
    pub text: String,
}

impl Materials {
    pub fn begin(
        &mut self,
        client: &mut host::SharedHost,
        context: host::ContextRef,
        id: ConversationId,
        revision: u64,
        selection: Rc<dyn Fn() -> bool>,
        wake: work_wake::WakeSender,
    ) {
        self.clear(client);
        if !client.gate.workspace_context_supported() {
            self.status = "Update the Eva coordinator to review saved Workspace materials.".into();
            return;
        }
        let Some(project) = context.project_id.clone() else {
            self.status =
                "Assign the task's saved Workspace Mission as the current Eva project first."
                    .into();
            return;
        };
        if self.pending.is_some() {
            self.status = "Workspace is finishing the previous materials check. Try again.".into();
            return;
        }
        self.scope = Some(context);
        self.selection = Some(selection);
        self.status = "Checking saved materials and their current project sources…".into();
        self.launch(id, revision, project, None, None, wake);
    }

    fn launch(
        &mut self,
        id: ConversationId,
        revision: u64,
        project: String,
        expected: Option<Source>,
        submitting: Option<String>,
        wake: work_wake::WakeSender,
    ) {
        let task = self
            .scope
            .as_ref()
            .and_then(|context| context.task_id.clone());
        let (sender, receiver) = mpsc::sync_channel(1);
        let generation = self.generation;
        std::thread::spawn(move || {
            let result = read_source(id, revision, project, task.as_deref(), expected.as_ref());
            let _ = sender.send(result);
            wake.notify();
        });
        self.pending = Some(Pending {
            generation,
            receiver,
            submitting,
        });
    }

    pub fn clear(&mut self, client: &mut host::SharedHost) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(review) = self
            .review
            .take()
            .filter(|_| client.gate.admits_work_card())
        {
            client.send(review.cancel());
        }
        self.scope = None;
        self.source = None;
        self.selection = None;
        self.question = None;
        self.status.clear();
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.review.as_ref().map(|review| review.deadline())
    }

    pub fn request_send(&mut self, question: String) {
        self.question = Some(question);
    }

    pub fn poll(
        &mut self,
        client: &mut host::SharedHost,
        context: Option<&host::ContextRef>,
        busy: bool,
        wake: work_wake::WakeSender,
    ) -> Option<Submitted> {
        if self.scope.is_some()
            && (!client.gate.admits_work_card()
                || self.scope.as_ref() != context
                || self.selection.as_ref().is_none_or(|valid| !valid())
                || self.deadline().is_some_and(|at| at <= Instant::now()))
        {
            self.clear(client);
            self.status = "The selected materials or Eva context changed. Review again.".into();
        }
        let completed =
            self.pending
                .as_ref()
                .and_then(|pending| match pending.receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                        "Workspace materials check ended before a receipt.".into(),
                    )),
                    Err(mpsc::TryRecvError::Empty) => None,
                });
        if let Some(result) = completed {
            let pending = self.pending.take().expect("completed request");
            if pending.generation != self.generation || self.scope.as_ref() != context {
                return None;
            }
            match result {
                Err(error) => {
                    self.clear(client);
                    self.status = error;
                }
                Ok(source) => {
                    if let Some(text) = pending.submitting {
                        if self.source.as_ref() != Some(&source) || busy {
                            self.clear(client);
                            self.status =
                                "The saved materials or reply changed. Review again.".into();
                            return None;
                        }
                        let review = self.review.take()?;
                        let context = context.cloned()?;
                        if !review.ready(&context, review.packet_id(), Instant::now()) {
                            client.send(review.cancel());
                            self.status = "The materials review expired. Review again.".into();
                            return None;
                        }
                        let id = uuid::Uuid::new_v4().to_string();
                        match review.submit(id.clone(), text.clone()) {
                            Ok(request) => {
                                client.send(request);
                                self.clear(client);
                                self.status = "Reviewed materials sent for this question.".into();
                                return Some(Submitted { id, context, text });
                            }
                            Err(error) => self.status = error,
                        }
                    } else {
                        let context = context.cloned()?;
                        match host::workspace_review::Review::begin(
                            source.packet.clone(),
                            context,
                            Instant::now(),
                        ) {
                            Ok((review, request)) => {
                                self.source = Some(source);
                                self.review = Some(review);
                                client.send(request);
                                self.status =
                                    "Waiting for Eva to confirm these exact saved materials…"
                                        .into();
                            }
                            Err(error) => self.status = error,
                        }
                    }
                }
            }
        }
        if let Some(question) = self.question.take() {
            if busy || question.trim().is_empty() || question.len() > 8192 {
                self.status =
                    "Enter a question up to 8192 UTF-8 bytes while no reply is running.".into();
            } else if let Some(source) = self.source.clone().filter(|_| self.pending.is_none()) {
                if self.review.as_ref().is_some_and(|review| {
                    context.is_some_and(|context| {
                        review.ready(context, review.packet_id(), Instant::now())
                    })
                }) {
                    self.status =
                        "Rechecking the saved revision and source anchors before sending…".into();
                    self.launch(
                        source.id.clone(),
                        source.revision,
                        source.project.clone(),
                        Some(source),
                        Some(question),
                        wake,
                    );
                }
            }
        }
        None
    }

    pub fn receive(&mut self, client: &mut host::SharedHost, reply: host::Reply) {
        if let Some(review) = self.review.as_mut() {
            match review.advance(reply) {
                Ok(Some(request)) => client.send(request),
                Ok(None) => {
                    if review.ready(review.context(), review.packet_id(), Instant::now()) {
                        self.status =
                            "Review the saved materials, then send an explicit question.".into();
                    }
                }
                Err(error) => {
                    self.clear(client);
                    self.status = error.into();
                }
            }
        }
    }
}

fn request(
    client: &mut WorkspaceClient,
    command: WorkspaceCommand,
) -> Result<WorkspaceReply, String> {
    let id = client.send(command)?;
    let deadline = Instant::now() + Duration::from_secs(18);
    while Instant::now() < deadline {
        for WorkspaceEvent::Reply { request_id, result } in client.poll() {
            if request_id == id {
                return result;
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    Err("Workspace did not confirm the material sources. Review again.".into())
}

fn read_source(
    id: ConversationId,
    revision: u64,
    project: String,
    task: Option<&str>,
    expected: Option<&Source>,
) -> Result<Source, String> {
    let mut client = WorkspaceClient::new();
    let WorkspaceReply::Native { snapshot, .. } = request(
        &mut client,
        WorkspaceCommand::InspectNative { id: id.clone() },
    )?
    else {
        return Err("Open a saved native task before reviewing its materials.".into());
    };
    if snapshot.id != id
        || snapshot.ownership_locked
        || task != Some(snapshot.task_id().to_string().as_str())
    {
        return Err("The native task owner changed. Reopen its context.".into());
    }
    let cwd = snapshot.row().cwd;
    let incarnation = snapshot.incarnation;
    let project_revision = if let Some(source) = expected {
        if source.cwd != cwd || source.incarnation != incarnation {
            return Err("The native task run changed. Review again.".into());
        }
        source.project_revision
    } else {
        let WorkspaceReply::Mission { mission, .. } = request(
            &mut client,
            WorkspaceCommand::ReadMission {
                id: project.clone(),
            },
        )?
        else {
            return Err("Choose the task's saved Workspace Mission as the Eva project.".into());
        };
        if mission.id != project {
            return Err("Workspace returned a different project.".into());
        }
        mission.revision
    };
    let WorkspaceReply::Context { context } = request(
        &mut client,
        WorkspaceCommand::ReadReviewedContext {
            id: id.clone(),
            expected_revision: revision,
            expected_cwd: cwd.clone(),
            expected_mission: project.clone(),
            expected_mission_revision: project_revision,
            expected_incarnation: incarnation.clone(),
        },
    )?
    else {
        return Err("Workspace did not return the saved materials.".into());
    };
    if context.conversation != id || context.revision != revision {
        return Err("The saved materials changed. Review again.".into());
    }
    let packet = packet(project.clone(), context)?;
    Ok(Source {
        id,
        revision,
        project,
        project_revision,
        cwd,
        incarnation,
        packet,
    })
}

fn packet(
    project_id: String,
    context: WorkspaceContext,
) -> Result<host::WorkspaceContextPacket, String> {
    let packet = host::WorkspaceContextPacket {
        schema_version: 1,
        project_id,
        conversation: context.conversation.0,
        revision: context.revision,
        goal: context.goal,
        completed: context.completed,
        remaining: context.remaining,
        constraints: context.constraints,
        materials: context
            .materials
            .into_iter()
            .map(|material| host::WorkspaceMaterial {
                id: material.id,
                label: material.label,
                text: material.text,
                kind: match material.kind {
                    MaterialKind::Note => host::WorkspaceMaterialKind::Note,
                    MaterialKind::FileExcerpt => host::WorkspaceMaterialKind::FileExcerpt,
                    MaterialKind::Diff => host::WorkspaceMaterialKind::Diff,
                    MaterialKind::Log => host::WorkspaceMaterialKind::Log,
                    MaterialKind::ConversationExcerpt => {
                        host::WorkspaceMaterialKind::ConversationExcerpt
                    }
                },
                source: material.source.map(|source| host::WorkspaceMaterialSource {
                    conversation: source.conversation.0,
                    event_id: source.event_id,
                    revision: source.revision,
                }),
                truncated: material.truncated,
            })
            .collect(),
    };
    if !packet.valid() {
        return Err("The exact saved materials are incompatible with this Eva coordinator.".into());
    }
    Ok(packet)
}

#[derive(Clone)]
pub(super) struct Pane {
    root: gtk::Expander,
    body: gtk::TextBuffer,
    status: gtk::Label,
    question: gtk::TextBuffer,
    send: gtk::Button,
    cancel: gtk::Button,
    packet_id: Rc<RefCell<Option<String>>>,
}

impl Pane {
    pub fn attach(parent: &gtk::Box, state: &Rc<RefCell<State>>) -> Self {
        let root = gtk::Expander::new(Some("Review saved project materials"));
        root.set_visible(false);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let view = gtk::TextView::new();
        view.set_editable(false);
        view.set_cursor_visible(false);
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.update_property(&[gtk::accessible::Property::Label(
            "Reviewed Workspace materials",
        )]);
        let body = view.buffer();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(160)
            .max_content_height(320)
            .propagate_natural_height(true)
            .child(&view)
            .build();
        content.append(&scroll);
        let status = gtk::Label::new(None);
        status.set_wrap(true);
        status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        status.set_xalign(0.0);
        content.append(&status);
        content.append(&gtk::Label::new(Some("Question about these materials")));
        let input = gtk::TextView::new();
        input.set_wrap_mode(gtk::WrapMode::WordChar);
        input.update_property(&[gtk::accessible::Property::Label(
            "Question about reviewed Workspace materials",
        )]);
        let question = input.buffer();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(80)
            .max_content_height(160)
            .propagate_natural_height(true)
            .child(&input)
            .build();
        content.append(&scroll);
        let send = gtk::Button::with_label("Send reviewed materials");
        let cancel = gtk::Button::with_label("Cancel material review");
        content.append(&send);
        content.append(&cancel);
        root.set_child(Some(&content));
        parent.append(&root);
        {
            let state = Rc::downgrade(state);
            let question = question.clone();
            send.connect_clicked(move |_| {
                if let Some(state) = state.upgrade() {
                    let mut state = state.borrow_mut();
                    state.materials.request_send(
                        question
                            .text(&question.start_iter(), &question.end_iter(), true)
                            .to_string(),
                    );
                    state.wake.notify();
                }
            });
        }
        {
            let state = Rc::downgrade(state);
            cancel.connect_clicked(move |_| {
                if let Some(state) = state.upgrade() {
                    let mut state = state.borrow_mut();
                    let State {
                        client, materials, ..
                    } = &mut *state;
                    materials.clear(client);
                    state.wake.notify();
                }
            });
        }
        Self {
            root,
            body,
            status,
            question,
            send,
            cancel,
            packet_id: Rc::new(RefCell::new(None)),
        }
    }

    pub fn render(&self, materials: &Materials, context: Option<&host::ContextRef>, busy: bool) {
        let review = materials.review.as_ref();
        let id = review.map(|review| review.packet_id().to_owned());
        let packet_changed = *self.packet_id.borrow() != id;
        if packet_changed {
            self.question.set_text("");
            *self.packet_id.borrow_mut() = id;
        }
        self.root
            .set_visible(review.is_some() || !materials.status.is_empty());
        if review.is_some() || !materials.status.is_empty() {
            self.root.set_expanded(true);
        }
        if let Some(review) = review.filter(|_| packet_changed) {
            let packet = review.packet();
            let mut text = format!("Project · {}\nConversation · {} · revision {}\n\nGoal\n{}\n\nCompleted\n{}\n\nRemaining\n{}\n\nConstraints\n{}", packet.project_id, packet.conversation, packet.revision, packet.goal, packet.completed, packet.remaining, packet.constraints);
            for material in &packet.materials {
                text.push_str(&format!(
                    "\n\n{} · {} · {:?}\n",
                    material.label, material.id, material.kind
                ));
                if let Some(source) = &material.source {
                    text.push_str(&format!(
                        "Source · {} · {} · revision {}\n",
                        source.conversation, source.event_id, source.revision
                    ));
                } else {
                    text.push_str("Authored material\n");
                }
                text.push_str(if material.truncated {
                    "Coverage · source excerpt is truncated\n"
                } else {
                    "Coverage · complete saved material\n"
                });
                text.push_str(&material.text);
            }
            if self
                .body
                .text(&self.body.start_iter(), &self.body.end_iter(), false)
                .as_str()
                != text
            {
                self.body.set_text(&text);
            }
        } else if packet_changed {
            self.body.set_text("");
        }
        self.status.set_text(&materials.status);
        self.send.set_sensitive(
            !busy
                && materials.pending.is_none()
                && context.is_some_and(|context| {
                    review.is_some_and(|review| {
                        review.ready(context, review.packet_id(), Instant::now())
                    })
                }),
        );
        self.cancel
            .set_sensitive(review.is_some() || materials.scope.is_some());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_packet_preserves_real_workspace_ids_and_complete_material_sources() {
        let id = ConversationId(r#"jterm:task:v1:["host","forge:/fixture/config.toml","81928119-c4a7-4d65-9612-d9ff607a4a18"]"#.into());
        let mut context = WorkspaceContext::empty(id.clone());
        context.revision = 9007199254740993;
        context
            .materials
            .push(jterm_core::agent_workspace::WorkspaceMaterial {
                id: "source".into(),
                label: "Revision proof".into(),
                kind: MaterialKind::ConversationExcerpt,
                text: "中文 <script>reviewed bytes</script>".into(),
                source: Some(jterm_core::agent_workspace::WorkspaceMaterialSource {
                    conversation: id.clone(),
                    event_id: "external:source/one".into(),
                    revision: "owner:v1".into(),
                }),
                truncated: true,
            });
        let mapped = packet("mission:fixture".into(), context.clone()).unwrap();
        assert_eq!(mapped.conversation, id.0);
        assert_eq!(mapped.revision, context.revision);
        assert_eq!(mapped.materials[0].text, context.materials[0].text);
        assert_eq!(
            mapped.materials[0].source.as_ref().unwrap().event_id,
            "external:source/one"
        );
        assert!(mapped.materials[0].truncated);
        let mut full = WorkspaceContext::empty(id);
        full.revision = 1;
        full.constraints = "x".repeat(jterm_core::agent_workspace::WORKSPACE_CONTEXT_BYTES);
        assert_eq!(
            packet("mission:fixture".into(), full)
                .unwrap()
                .constraints
                .len(),
            65536
        );
    }
}
