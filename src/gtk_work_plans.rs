//! GTK controls over the shared Eva plan work card.
use super::gtk;
use companion_host::{
    plan_work_card::{Action, DraftTask, Proposal, Review, View},
    ContextRef,
};
use gtk::prelude::*;
use std::{cell::RefCell, rc::Rc};

type ActionSink = Rc<dyn Fn(u64, Action) -> Result<(), String>>;

const ROLES: [(&str, &str); 6] = [
    ("architect", "Architect"),
    ("research", "Research"),
    ("coding", "Coding"),
    ("testing", "Testing"),
    ("review", "Review"),
    ("optimization", "Optimization"),
];

#[derive(Clone)]
pub(super) struct PlanPane(Rc<Controls>);

struct Controls {
    root: gtk::Expander,
    refresh: gtk::Button,
    list: Picker,
    review: gtk::Button,
    status: gtk::Label,
    graph: gtk::Label,
    target: Picker,
    suggestion: Picker,
    suggestion_text: gtk::Label,
    bind: gtk::Button,
    bound: gtk::Label,
    approve: gtk::Button,
    confirm_retirement: gtk::CheckButton,
    retire: gtk::Button,
    transfer_address: gtk::Entry,
    transfer_destination: gtk::Entry,
    transfer_export: gtk::Button,
    transfer_offer: gtk::Entry,
    transfer_code: gtk::Entry,
    transfer_claim: gtk::Button,
    task_id: gtk::Entry,
    role: Picker,
    goal: gtk::Entry,
    dependencies: gtk::Entry,
    add: gtk::Button,
    remove: gtk::Button,
    save: gtk::Button,
    draft_summary: gtk::Label,
    draft: RefCell<Vec<DraftTask>>,
    scope: RefCell<Option<ContextRef>>,
    view: RefCell<Option<View>>,
    signature: RefCell<String>,
    saved_plan: RefCell<Option<String>>,
    preferred_plan: RefCell<Option<String>>,
    binding_choices: RefCell<String>,
    action: ActionSink,
}

fn row() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, 6)
}

fn label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.);
    label.set_wrap(true);
    label.set_max_width_chars(40);
    label.set_selectable(true);
    label
}

fn entry(name: &str, limit: i32) -> gtk::Entry {
    let input = gtk::Entry::new();
    input.set_placeholder_text(Some(name));
    input.set_max_length(limit);
    input.update_property(&[gtk::accessible::Property::Label(name)]);
    input
}

struct Picker {
    widget: gtk::DropDown,
    ids: RefCell<Vec<String>>,
}

fn picker(name: &str) -> Picker {
    let widget = gtk::DropDown::from_strings(&[]);
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
    Picker {
        widget,
        ids: RefCell::default(),
    }
}

fn active(picker: &Picker) -> Option<String> {
    picker
        .ids
        .borrow()
        .get(picker.widget.selected() as usize)
        .filter(|id| !id.is_empty())
        .cloned()
}

fn select(picker: &Picker, id: &str) {
    let index = picker.ids.borrow().iter().position(|value| value == id);
    picker.widget.set_selected(index.unwrap_or_default() as u32);
}

fn fill(picker: &Picker, prompt: &str, values: &[(String, String)], preferred: Option<&str>) {
    let previous = preferred.map(str::to_owned).or_else(|| active(picker));
    let labels: Vec<_> = std::iter::once(prompt)
        .chain(values.iter().map(|(_, text)| text.as_str()))
        .collect();
    let ids = std::iter::once(String::new())
        .chain(values.iter().map(|(id, _)| id.clone()))
        .collect();
    *picker.ids.borrow_mut() = ids;
    picker
        .widget
        .set_model(Some(&gtk::StringList::new(&labels)));
    select(picker, previous.as_deref().unwrap_or_default());
}

fn connect(button: &gtk::Button, controls: &Rc<Controls>, action: impl Fn(&Controls) + 'static) {
    let weak = Rc::downgrade(controls);
    button.connect_clicked(move |_| {
        if let Some(controls) = weak.upgrade() {
            action(&controls);
        }
    });
}

impl PlanPane {
    pub(super) fn attach(parent: &gtk::Box, action: ActionSink) -> Self {
        let root = gtk::Expander::new(Some("Project plans"));
        root.set_visible(false);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.set_child(Some(&body));
        parent.append(&root);

        let controls = Rc::new(Controls {
            root,
            refresh: gtk::Button::with_label("Refresh plans"),
            list: picker("Saved plan"),
            review: gtk::Button::with_label("Review plan"),
            status: label(),
            graph: label(),
            target: picker("Ready plan node"),
            suggestion: picker("Eva task suggestion"),
            suggestion_text: label(),
            bind: gtk::Button::with_label("Bind suggestion"),
            bound: label(),
            approve: gtk::Button::with_label("Approve task for this node"),
            confirm_retirement: gtk::CheckButton::with_label("Confirm retirement of reviewed plan"),
            retire: gtk::Button::with_label("Retire plan"),
            transfer_address: entry("Plan receiver address", 2048),
            transfer_destination: entry("Destination pane address", 2048),
            transfer_export: gtk::Button::with_label("Create plan transfer code"),
            transfer_offer: entry("Plan transfer offer code", 128),
            transfer_code: entry("Plan transfer code", 128),
            transfer_claim: gtk::Button::with_label("Claim plan"),
            task_id: entry("Plan task ID", 128),
            role: picker("Plan task role"),
            goal: entry("Plan task goal", 4096),
            dependencies: entry("Plan dependencies", 4096),
            add: gtk::Button::with_label("Add task"),
            remove: gtk::Button::with_label("Remove last task"),
            save: gtk::Button::with_label("Save plan"),
            draft_summary: label(),
            draft: RefCell::default(),
            scope: RefCell::default(),
            view: RefCell::default(),
            signature: RefCell::default(),
            saved_plan: RefCell::default(),
            preferred_plan: RefCell::default(),
            binding_choices: RefCell::default(),
            action,
        });
        let browse = row();
        browse.append(&controls.refresh);
        browse.append(&controls.list.widget);
        browse.append(&controls.review);
        body.append(&browse);
        body.append(&controls.status);
        body.append(&controls.graph);
        body.append(&controls.target.widget);
        body.append(&controls.suggestion.widget);
        body.append(&controls.suggestion_text);
        body.append(&controls.bind);
        body.append(&controls.bound);
        body.append(&controls.approve);
        body.append(&controls.confirm_retirement);
        body.append(&controls.retire);

        let transfer = gtk::Expander::new(Some("Transfer plan control"));
        let transfer_panel = gtk::Box::new(gtk::Orientation::Vertical, 4);
        transfer.set_child(Some(&transfer_panel));
        controls.transfer_address.set_editable(false);
        controls.transfer_offer.set_editable(false);
        let address_label = label();
        address_label.set_text("Plan receiver address");
        transfer_panel.append(&address_label);
        transfer_panel.append(&controls.transfer_address);
        transfer_panel.append(&controls.transfer_destination);
        transfer_panel.append(&controls.transfer_export);
        transfer_panel.append(&controls.transfer_offer);
        transfer_panel.append(&controls.transfer_code);
        transfer_panel.append(&controls.transfer_claim);
        body.append(&transfer);

        let author = gtk::Expander::new(Some("Author a plan"));
        let form = gtk::Box::new(gtk::Orientation::Vertical, 4);
        author.set_child(Some(&form));
        body.append(&author);
        let roles: Vec<_> = ROLES
            .iter()
            .map(|(id, label)| (id.to_string(), label.to_string()))
            .collect();
        fill(&controls.role, "Choose a role", &roles, Some("coding"));
        form.append(&controls.draft_summary);
        form.append(&controls.task_id);
        form.append(&controls.role.widget);
        form.append(&controls.goal);
        form.append(&controls.dependencies);
        let editing = row();
        editing.append(&controls.add);
        editing.append(&controls.remove);
        editing.append(&controls.save);
        form.append(&editing);

        connect(&controls.refresh, &controls, |c| {
            c.dispatch(Action::Catalog)
        });
        connect(&controls.review, &controls, |c| {
            if let Some(plan_id) = active(&c.list) {
                c.dispatch(Action::Review { plan_id });
            }
        });
        connect(&controls.bind, &controls, |c| {
            let view = c.view.borrow();
            if let (Some(review), Some(node_id), Some(proposal)) = (
                c.selected_review(view.as_ref()),
                active(&c.target),
                c.selected_proposal(view.as_ref()),
            ) {
                c.dispatch(Action::Bind {
                    plan_id: review.plan_id.clone(),
                    node_id,
                    proposal_id: proposal.proposal_id.clone(),
                    proposal_digest: proposal.digest.clone(),
                });
            }
        });
        connect(&controls.approve, &controls, |c| {
            if let Some(binding) = c.view.borrow().as_ref().and_then(|v| v.binding.as_ref()) {
                c.dispatch(Action::Approve {
                    selection_id: binding.selection_id.clone(),
                });
            }
        });
        connect(&controls.retire, &controls, |c| {
            if !c.confirm_retirement.is_active() {
                return;
            }
            let view = c.view.borrow();
            if let Some(review) = c.selected_review(view.as_ref()) {
                if let Some(digest) = &review.retirement_digest {
                    c.confirm_retirement.set_active(false);
                    c.dispatch(Action::Retire {
                        plan_id: review.plan_id.clone(),
                        digest: digest.clone(),
                    });
                }
            }
        });
        connect(&controls.transfer_export, &controls, |c| {
            if let Some(review) = c.selected_review(c.view.borrow().as_ref()) {
                c.dispatch(Action::Export {
                    plan_id: review.plan_id.clone(),
                    receiver_address: c.transfer_destination.text().to_string(),
                });
            }
        });
        connect(&controls.transfer_claim, &controls, |c| {
            c.dispatch(Action::Claim {
                code: c.transfer_code.text().to_string(),
            })
        });
        connect(&controls.add, &controls, Controls::add_task);
        connect(&controls.remove, &controls, |c| {
            c.draft.borrow_mut().pop();
            c.render_draft();
            c.update_buttons();
        });
        connect(&controls.save, &controls, |c| {
            c.dispatch(Action::Create {
                tasks: c.draft.borrow().clone(),
            })
        });

        for select in [&controls.list, &controls.target, &controls.suggestion] {
            let weak = Rc::downgrade(&controls);
            select.widget.connect_selected_notify(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.render_review();
                }
            });
        }
        let weak = Rc::downgrade(&controls);
        controls.confirm_retirement.connect_toggled(move |_| {
            if let Some(c) = weak.upgrade() {
                c.update_buttons();
            }
        });
        for input in [
            &controls.task_id,
            &controls.goal,
            &controls.dependencies,
            &controls.transfer_destination,
            &controls.transfer_code,
        ] {
            let weak = Rc::downgrade(&controls);
            input.connect_changed(move |_| {
                if let Some(c) = weak.upgrade() {
                    c.update_buttons();
                }
            });
        }
        controls.update_buttons();
        Self(controls)
    }

    pub(super) fn render(&self, scope: Option<&ContextRef>, view: Option<View>) {
        let c = &self.0;
        let new_origin = scope.zip(c.scope.borrow().as_ref()).is_none_or(|(a, b)| {
            a.host_id != b.host_id || a.pane_id != b.pane_id || a.project_id != b.project_id
        });
        let new_revision = c.scope.borrow().as_ref() != scope;
        *c.scope.borrow_mut() = scope.cloned();
        let signature = serde_json::to_string(&view).expect("serialize plan work card");
        if !new_revision && *c.signature.borrow() == signature {
            return;
        }
        *c.signature.borrow_mut() = signature;
        let saved = view.as_ref().and_then(|view| view.saved_plan.clone());
        let claimed = view
            .as_ref()
            .is_some_and(|view| view.status == "Plan claimed. Review it in this pane.")
            && c.view
                .borrow()
                .as_ref()
                .is_none_or(|view| view.status != "Plan claimed. Review it in this pane.");
        let new_save = saved.is_some() && *c.saved_plan.borrow() != saved;
        *c.saved_plan.borrow_mut() = saved.clone();
        let old_rows = c.catalog_rows();
        *c.view.borrow_mut() = view;
        c.root.set_visible(c.view.borrow().is_some());
        if new_origin || new_save {
            c.draft.borrow_mut().clear();
            c.clear_editor();
            c.render_draft();
            *c.preferred_plan.borrow_mut() = saved;
        }
        let rows = c.catalog_rows();
        if old_rows != rows || new_origin || new_save {
            let preferred = c.preferred_plan.borrow().clone();
            fill(&c.list, "Choose a plan", &rows, preferred.as_deref());
            if preferred
                .as_deref()
                .is_some_and(|id| rows.iter().any(|row| row.0 == id))
            {
                c.preferred_plan.borrow_mut().take();
            }
        }
        if new_revision {
            c.confirm_retirement.set_active(false);
            c.transfer_destination.set_text("");
            c.transfer_code.set_text("");
        } else if claimed {
            c.transfer_code.set_text("");
        }
        let view = c.view.borrow();
        c.status.set_text(view.as_ref().map_or("", |v| {
            if v.status.is_empty() && v.loaded && v.rows.is_empty() {
                "No saved plans in this project."
            } else {
                v.status.as_str()
            }
        }));
        drop(view);
        c.render_review();
    }
}

impl Controls {
    fn dispatch(&self, action: Action) {
        if let Some(scope) = self.scope.borrow().as_ref() {
            if let Err(error) = (self.action)(scope.revision, action) {
                self.status.set_text(&error);
            }
        }
    }

    fn catalog_rows(&self) -> Vec<(String, String)> {
        self.view.borrow().as_ref().map_or_else(Vec::new, |view| {
            view.rows
                .iter()
                .map(|row| {
                    (
                        row.plan_id.clone(),
                        format!("{} · {}", row.label, row.state),
                    )
                })
                .collect()
        })
    }

    fn selected_review<'a>(&self, view: Option<&'a View>) -> Option<&'a Review> {
        let plan = active(&self.list)?;
        view?
            .review
            .as_ref()
            .filter(|review| review.plan_id == plan)
    }

    fn selected_proposal<'a>(&self, view: Option<&'a View>) -> Option<&'a Proposal> {
        let choice = active(&self.suggestion)?;
        view?
            .proposals
            .iter()
            .find(|proposal| proposal.proposal_id == choice)
    }

    fn render_review(&self) {
        let view = self.view.borrow();
        let review = self.selected_review(view.as_ref());
        let nodes: Vec<_> = review
            .into_iter()
            .flat_map(|review| &review.nodes)
            .filter(|node| node.state == "ready")
            .map(|node| (node.node_id.clone(), node.node_id.clone()))
            .collect();
        let proposals: Vec<_> = view
            .as_ref()
            .into_iter()
            .flat_map(|v| &v.proposals)
            .map(|p| (p.proposal_id.clone(), p.title.clone()))
            .collect();
        let key = serde_json::to_string(&(review.map(|r| &r.plan_id), &nodes, &proposals))
            .expect("review options");
        if *self.binding_choices.borrow() != key {
            *self.binding_choices.borrow_mut() = key;
            drop(view);
            fill(&self.target, "Choose a ready node", &nodes, None);
            fill(
                &self.suggestion,
                "Choose a task suggestion",
                &proposals,
                None,
            );
            self.confirm_retirement.set_active(false);
        } else {
            drop(view);
        }

        let view = self.view.borrow();
        let review = self.selected_review(view.as_ref());
        self.graph.set_visible(review.is_some());
        let graph = review.map_or_else(String::new, |review| {
            review
                .nodes
                .iter()
                .map(|node| {
                    let detail = review.graph["tasks"].as_array().and_then(|tasks| {
                        tasks
                            .iter()
                            .find(|task| task["id"].as_str() == Some(&node.node_id))
                    });
                    let mut lines = vec![format!("{} · {}", node.node_id, node.state)];
                    if let Some(task) = detail {
                        if let Some(description) = task["description"].as_str() {
                            lines.push(description.into());
                        }
                        if let Some(role) = task["role"].as_str() {
                            lines.push(role.into());
                        }
                        if let Some(dependencies) = task["dependencies"].as_array() {
                            let names: Vec<_> = dependencies
                                .iter()
                                .filter_map(serde_json::Value::as_str)
                                .collect();
                            if !names.is_empty() {
                                lines.push(format!("Depends on {}", names.join(", ")));
                            }
                        }
                    }
                    if let Some(operation) = &node.operation_id {
                        lines.push(format!("Operation {operation}"));
                    }
                    if let Some(proof) = &node.proof {
                        lines.push(serde_json::to_string_pretty(proof).expect("execution proof"));
                    }
                    lines.join("\n")
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        });
        if self.graph.text() != graph {
            self.graph.set_text(&graph);
        }
        drop(view);
        self.update_buttons();
    }

    fn update_buttons(&self) {
        let view = self.view.borrow();
        let view = view.as_ref();
        let busy = view.is_none_or(|view| view.pending);
        let review = self.selected_review(view);
        let binding = view
            .and_then(|view| view.binding.as_ref())
            .filter(|binding| review.is_some_and(|review| review.plan_id == binding.plan_id));
        let possible = review.is_some_and(|r| r.nodes.iter().any(|node| node.state == "ready"))
            && view.is_some_and(|v| !v.proposals.is_empty());
        self.refresh.set_sensitive(!busy);
        self.list
            .widget
            .set_sensitive(!busy && view.is_some_and(|v| !v.rows.is_empty()));
        self.review
            .set_sensitive(!busy && active(&self.list).is_some());
        let choose = possible && binding.is_none();
        self.target.widget.set_visible(choose);
        self.suggestion.widget.set_visible(choose);
        self.bind.set_visible(choose);
        self.target.widget.set_sensitive(choose && !busy);
        self.suggestion.widget.set_sensitive(choose && !busy);
        let proposal = self.selected_proposal(view);
        self.suggestion_text
            .set_visible(choose && proposal.is_some());
        self.suggestion_text
            .set_text(proposal.map_or("", |proposal| proposal.text.as_str()));
        self.bind.set_sensitive(
            choose
                && !busy
                && view.is_some_and(|v| v.binding.is_none())
                && active(&self.target).is_some()
                && proposal.is_some(),
        );
        self.bound.set_visible(binding.is_some());
        self.bound
            .set_text(&binding.map_or_else(String::new, |binding| {
                format!("Bound to {}\n\n{}", binding.node_id, binding.text)
            }));
        self.approve.set_visible(binding.is_some());
        self.approve.set_sensitive(!busy && binding.is_some());
        let can_retire = review.is_some_and(|r| r.retirement_digest.is_some()) && binding.is_none();
        self.confirm_retirement.set_visible(can_retire);
        self.confirm_retirement.set_sensitive(!busy && can_retire);
        self.retire.set_visible(can_retire);
        self.retire
            .set_sensitive(!busy && can_retire && self.confirm_retirement.is_active());
        let address = view.map_or("", |view| view.receiver_address.as_str());
        if self.transfer_address.text().as_str() != address {
            self.transfer_address.set_text(address);
        }
        let offer = view
            .and_then(|view| view.transfer.as_ref())
            .filter(|offer| review.is_some_and(|review| review.plan_id == offer.plan_id));
        self.transfer_offer.set_visible(offer.is_some());
        let code = offer.map_or("", |offer| offer.code.as_str());
        if self.transfer_offer.text().as_str() != code {
            self.transfer_offer.set_text(code);
        }
        self.transfer_destination.set_sensitive(!busy);
        self.transfer_code.set_sensitive(!busy);
        self.transfer_export.set_sensitive(
            !busy && review.is_some() && !self.transfer_destination.text().trim().is_empty(),
        );
        self.transfer_claim
            .set_sensitive(!busy && !self.transfer_code.text().trim().is_empty());

        let draft_size = self.draft.borrow().len();
        let unfinished = [&self.task_id, &self.goal, &self.dependencies]
            .iter()
            .any(|entry| !entry.text().trim().is_empty());
        self.add.set_sensitive(
            !busy
                && draft_size < 32
                && !self.task_id.text().trim().is_empty()
                && !self.goal.text().trim().is_empty(),
        );
        self.remove.set_sensitive(!busy && draft_size > 0);
        self.save.set_sensitive(
            !busy && view.is_some_and(|v| v.loaded) && draft_size > 0 && !unfinished,
        );
        for input in [&self.task_id, &self.goal, &self.dependencies] {
            input.set_sensitive(!busy);
        }
        self.role.widget.set_sensitive(!busy);
    }

    fn add_task(&self) {
        let id = self.task_id.text().trim().to_owned();
        let description = self.goal.text().trim().to_owned();
        if id.is_empty()
            || description.is_empty()
            || self.draft.borrow().iter().any(|task| task.id == id)
        {
            self.status
                .set_text("Give each task a unique ID and a goal.");
            return;
        }
        let dependencies = self
            .dependencies
            .text()
            .split(',')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
        self.draft.borrow_mut().push(DraftTask {
            id,
            role: active(&self.role).unwrap_or_else(|| "coding".into()),
            description,
            dependencies,
        });
        self.clear_editor();
        self.render_draft();
        self.update_buttons();
        self.task_id.grab_focus();
    }

    fn clear_editor(&self) {
        for entry in [&self.task_id, &self.goal, &self.dependencies] {
            entry.set_text("");
        }
        select(&self.role, "coding");
    }

    fn render_draft(&self) {
        let lines = self
            .draft
            .borrow()
            .iter()
            .map(|task| {
                let suffix = if task.dependencies.is_empty() {
                    String::new()
                } else {
                    format!(" · depends on {}", task.dependencies.join(", "))
                };
                format!("{} · {} · {}{suffix}", task.id, task.role, task.description)
            })
            .collect::<Vec<_>>();
        self.draft_summary.set_visible(!lines.is_empty());
        self.draft_summary.set_text(&lines.join("\n"));
    }
}
