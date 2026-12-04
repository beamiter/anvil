//! Remote catalog observation and explicitly selected project terminal views.
use super::workspace_remote::RemoteWorkspace;
use gtk::prelude::*;
use relm4::gtk;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone)]
struct Surface {
    state: Rc<RefCell<RemoteWorkspace>>,
    #[cfg(anvil_shared_terminal)]
    project: project::Surface,
    status: gtk::Label,
    scope: gtk::Label,
    catalog: gtk::Box,
    hits: gtk::Box,
    catalog_more: gtk::Button,
    search_more: gtk::Button,
    refresh: gtk::Button,
    connect: gtk::Button,
    search: gtk::SearchEntry,
    document: gtk::TextBuffer,
    document_status: gtk::Label,
    catalog_signature: Rc<RefCell<String>>,
    search_signature: Rc<RefCell<String>>,
    document_signature: Rc<RefCell<String>>,
}
fn label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label
}

pub(crate) fn show(parent: &impl IsA<gtk::Window>) {
    let state = Rc::new(RefCell::new(RemoteWorkspace::default()));
    let title = if cfg!(anvil_shared_terminal) {
        "Remote Workspace"
    } else {
        "Remote workspace · read only"
    };
    let window = gtk::Window::builder()
        .title(title)
        .transient_for(parent)
        .modal(true)
        .default_width(620)
        .default_height(760)
        .build();
    window.add_css_class("workspace-surface");
    let body = gtk::Box::new(gtk::Orientation::Vertical, 10);
    body.set_margin_top(16);
    body.set_margin_bottom(16);
    body.set_margin_start(16);
    body.set_margin_end(16);
    let heading = label(title);
    heading.add_css_class("title-2");
    body.append(&heading);
    body.append(&label("Connect through an existing SSH alias to an already-running workspace host. Strict known-host checks and BatchMode use your existing SSH setup. This viewer does not start a host, task, terminal or provider."));
    let alias = gtk::Entry::new();
    alias.set_placeholder_text(Some("SSH config alias"));
    alias.set_hexpand(true);
    body.append(&label("SSH alias"));
    body.append(&alias);
    let executable = gtk::Entry::new();
    executable.set_placeholder_text(Some(
        "Absolute remote path to the updated terminal executable",
    ));
    executable.set_hexpand(true);
    body.append(&label("Remote executable"));
    body.append(&executable);
    let host_id = gtk::Entry::new();
    host_id.set_placeholder_text(Some("Expected workspace host identity"));
    host_id.set_hexpand(true);
    body.append(&label("Expected host ID"));
    body.append(&host_id);
    body.append(&label("On the remote machine, obtain the identity with: <terminal executable> --jterm-workspace-host-id. Protocol and identity must match before any catalog is read."));
    let target = label("No remote workspace connected.");
    target.set_selectable(true);
    body.append(&target);
    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let connect = gtk::Button::with_label("Connect read only");
    connect.add_css_class("suggested-action");
    controls.append(&connect);
    let disconnect = gtk::Button::with_label("Disconnect");
    controls.append(&disconnect);
    body.append(&controls);
    let refresh = gtk::Button::with_label("Refresh remote catalog");
    refresh.set_halign(gtk::Align::Start);
    body.append(&refresh);
    let status = label("");
    status.add_css_class("dim-label");
    body.append(&status);
    #[cfg(anvil_shared_terminal)]
    let project = project::Surface::new(&body);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Search the remote index"));
    search.set_sensitive(false);
    body.append(&search);
    let scope = label("All remote conversations");
    body.append(&scope);
    let all = gtk::Button::with_label("All remote conversations");
    all.set_halign(gtk::Align::Start);
    body.append(&all);
    let catalog = gtk::Box::new(gtk::Orientation::Vertical, 4);
    body.append(&catalog);
    let catalog_more = gtk::Button::with_label("More remote conversations");
    body.append(&catalog_more);
    let hits = gtk::Box::new(gtk::Orientation::Vertical, 4);
    body.append(&hits);
    let search_more = gtk::Button::with_label("More remote history matches");
    body.append(&search_more);
    let document_status = label("Select an exact history match to read its saved evidence.");
    body.append(&document_status);
    let view = gtk::TextView::new();
    view.add_css_class("workspace-material-editor");
    view.set_editable(false);
    view.set_cursor_visible(false);
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_top_margin(8);
    view.set_bottom_margin(24);
    view.set_left_margin(8);
    view.set_right_margin(8);
    let document = view.buffer();
    let doc_scroll = gtk::ScrolledWindow::new();
    doc_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    doc_scroll.set_min_content_height(200);
    doc_scroll.set_max_content_height(420);
    doc_scroll.set_propagate_natural_height(true);
    doc_scroll.set_child(Some(&view));
    body.append(&doc_scroll);
    let root = gtk::ScrolledWindow::new();
    root.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    root.set_child(Some(&body));
    super::workspace_navigation::wrap_button_labels(&body);
    window.set_child(Some(&root));
    let surface = Surface {
        state: state.clone(),
        #[cfg(anvil_shared_terminal)]
        project: project.clone(),
        status,
        scope,
        catalog,
        hits,
        catalog_more: catalog_more.clone(),
        search_more: search_more.clone(),
        refresh: refresh.clone(),
        connect: connect.clone(),
        search: search.clone(),
        document,
        document_status,
        catalog_signature: Rc::new(RefCell::new(String::new())),
        search_signature: Rc::new(RefCell::new(String::new())),
        document_signature: Rc::new(RefCell::new(String::new())),
    };
    let model = state.clone();
    let entry = search.clone();
    connect.connect_clicked(move |_| {
        let alias = alias.text().to_string();
        let executable = executable.text().to_string();
        let host = host_id.text().to_string();
        entry.set_text("");
        target.set_text(&format!(
            "Requested target: {}\nProgram: {}\nExpected host: {}",
            alias.trim(),
            executable.trim(),
            host.trim()
        ));
        model.borrow_mut().connect(&alias, &executable, &host);
    });
    let model = state.clone();
    disconnect.connect_clicked(move |_| model.borrow_mut().disconnect());
    let model = state.clone();
    refresh.connect_clicked(move |_| model.borrow_mut().refresh());
    let model = state.clone();
    catalog_more.connect_clicked(move |_| model.borrow_mut().load_more_catalog());
    let model = state.clone();
    search_more.connect_clicked(move |_| model.borrow_mut().load_more_search());
    let model = state.clone();
    search.connect_search_changed(move |entry| {
        let conversation = model.borrow().conversation().cloned();
        model.borrow_mut().set_search(&entry.text(), conversation);
    });
    let model = state.clone();
    let entry = search.clone();
    all.connect_clicked(move |_| {
        entry.set_text("");
        model.borrow_mut().set_search("", None);
    });
    #[cfg(anvil_shared_terminal)]
    {
        let project = project.clone();
        window.connect_hide(move |_| project.disconnect());
    }
    let model = state.clone();
    window.connect_close_request(move |_| {
        #[cfg(anvil_shared_terminal)]
        project.disconnect();
        model.borrow_mut().disconnect();
        gtk::glib::Propagation::Proceed
    });
    surface.render();
    let weak = window.downgrade();
    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(window) = weak.upgrade().filter(|window| window.is_visible()) else {
            return gtk::glib::ControlFlow::Break;
        };
        surface.state.borrow_mut().poll();
        surface.render();
        drop(window);
        gtk::glib::ControlFlow::Continue
    });
    window.present();
}

impl Surface {
    fn render(&self) {
        let state = self.state.borrow();
        #[cfg(anvil_shared_terminal)]
        self.project.sync(state.project_host());
        let status = if let Some(notice) = &state.notice {
            notice.clone()
        } else if state.loading {
            "Loading the remote catalog…".into()
        } else if state.search_loading {
            "Searching the remote index…".into()
        } else if state.connected {
            format!(
                "Verified catalog · {} of {} entries loaded · {}",
                state.rows.len(),
                state.total,
                state.page.coverage.label()
            )
        } else {
            "Not connected. Enter all three connection fields to continue.".into()
        };
        self.status.set_text(&status);
        self.connect.set_sensitive(!state.loading);
        self.refresh
            .set_sensitive(state.connected && !state.loading);
        self.search.set_sensitive(state.connected);
        self.catalog.set_visible(!state.searching());
        self.hits.set_visible(state.searching());
        self.catalog_more
            .set_visible(!state.searching() && state.next_before.is_some());
        self.catalog_more.set_sensitive(!state.loading);
        self.search_more
            .set_visible(state.searching() && state.page.next_before.is_some());
        self.search_more.set_sensitive(!state.search_loading);
        let scope = state
            .conversation()
            .and_then(|id| state.rows.iter().find(|row| &row.id == id))
            .map(|row| format!("Remote history: {}", row.title))
            .unwrap_or_else(|| "All remote conversations".into());
        self.scope.set_text(&scope);
        let signature = format!(
            "{}:{}",
            state.generation(),
            state
                .rows
                .iter()
                .map(|row| format!("{}:{}:{}", row.id, row.updated_at_ms, row.title))
                .collect::<Vec<_>>()
                .join("\n")
        );
        if *self.catalog_signature.borrow() != signature {
            *self.catalog_signature.borrow_mut() = signature;
            while let Some(child) = self.catalog.first_child() {
                self.catalog.remove(&child);
            }
            for row in &state.rows {
                let button = gtk::Button::new();
                button.add_css_class("flat");
                let text = label(&format!(
                    "{}\n{} · {}\n{}",
                    row.title,
                    row.provider,
                    row.presentation().status_label,
                    row.cwd
                ));
                button.set_child(Some(&text));
                button.set_tooltip_text(Some(
                    "Search this remote conversation's saved history. No runtime is activated.",
                ));
                let model = self.state.clone();
                let generation = state.generation();
                let id = row.id.clone();
                let entry = self.search.clone();
                button.connect_clicked(move |_| {
                    if model.borrow().generation() == generation
                        && model.borrow().rows.iter().any(|row| row.id == id)
                    {
                        model
                            .borrow_mut()
                            .set_search(&entry.text(), Some(id.clone()));
                    }
                });
                self.catalog.append(&button);
            }
        }
        let signature = format!(
            "{}:{}",
            state.generation(),
            state
                .page
                .hits
                .iter()
                .map(|hit| {
                    format!(
                        "{}:{}:{}",
                        hit.row.id, hit.anchor.event_id, hit.anchor.revision
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        );
        if *self.search_signature.borrow() != signature {
            *self.search_signature.borrow_mut() = signature;
            while let Some(child) = self.hits.first_child() {
                self.hits.remove(&child);
            }
            for hit in &state.page.hits {
                let button = gtk::Button::new();
                button.add_css_class("flat");
                let text = label(&format!(
                    "{} · {}\n{}",
                    hit.row.title,
                    hit.source.label(),
                    hit.snippet
                ));
                button.set_child(Some(&text));
                let model = self.state.clone();
                let generation = state.generation();
                let hit = hit.clone();
                button.connect_clicked(move |_| {
                    if model.borrow().generation() == generation {
                        model.borrow_mut().open_hit(hit.clone());
                    }
                });
                self.hits.append(&button);
            }
        }
        let signature = format!(
            "{}:{:?}:{}:{:?}",
            state.generation(),
            state
                .document
                .as_ref()
                .map(|doc| (&doc.conversation, &doc.event_id, &doc.revision)),
            state.document_loading,
            state.notice
        );
        if *self.document_signature.borrow() != signature {
            *self.document_signature.borrow_mut() = signature;
            if let Some(document) = &state.document {
                self.document_status.set_text(&format!(
                    "Remote evidence · {} · revision {}{}",
                    document.source.label(),
                    document.revision,
                    if document.truncated {
                        " · partial indexed excerpt"
                    } else {
                        ""
                    }
                ));
                self.document.set_text(&document.text);
            } else {
                self.document_status.set_text(if state.document_loading {
                    "Reading the exact remote evidence revision…"
                } else {
                    "Select an exact history match to read its saved evidence."
                });
                self.document.set_text("");
            }
        }
    }
}

#[cfg(anvil_shared_terminal)]
mod project {
    use super::*;
    use jterm_core::agent_workspace::{
        controllers::project::ProjectWorkspace, ConversationKind, ProjectWorkingSetState,
        WorkspaceSshHost, WorkspaceViewportOperation as Operation,
    };
    use jterm_gtk_view::{WorkspaceViewport, WorkspaceViewportInput};

    #[derive(Clone)]
    pub(super) struct Surface {
        state: Rc<RefCell<ProjectWorkspace>>,
        root: gtk::Entry,
        review: gtk::Button,
        entries: gtk::Box,
        status: gtk::Label,
        detach: gtk::Button,
        resize: gtk::Button,
        paste: gtk::Button,
        output: gtk::TextBuffer,
        viewport: Rc<WorkspaceViewport>,
        viewport_scroll: gtk::ScrolledWindow,
        snapshot_signature: Rc<RefCell<String>>,
        frame_signature: Rc<RefCell<String>>,
    }

    impl Surface {
        pub(super) fn new(body: &gtk::Box) -> Self {
            let heading = label("Project working set");
            heading.add_css_class("title-3");
            body.append(&heading);
            let root = gtk::Entry::new();
            root.set_placeholder_text(Some("Absolute project root on the connected host"));
            root.update_property(&[gtk::accessible::Property::Label("Project root")]);
            body.append(&label("Project root"));
            body.append(&root);
            let review = gtk::Button::with_label("Review project");
            review.set_halign(gtk::Align::Start);
            body.append(&review);
            let status = label("");
            status.set_selectable(true);
            body.append(&status);
            let entries = gtk::Box::new(gtk::Orientation::Vertical, 8);
            body.append(&entries);
            let state = Rc::new(RefCell::new(ProjectWorkspace::default()));
            let send = state.clone();
            let viewport = WorkspaceViewport::new(move |input| {
                let operation = match input {
                    WorkspaceViewportInput::Text(text) => Operation::Text { text },
                    WorkspaceViewportInput::Key {
                        name,
                        shift,
                        alt,
                        ctrl,
                    } => Operation::Key {
                        name,
                        shift,
                        alt,
                        ctrl,
                    },
                };
                let _ = send.borrow_mut().send(operation);
            });
            let scroll = gtk::ScrolledWindow::new();
            scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
            scroll.set_min_content_height(240);
            scroll.set_max_content_height(460);
            scroll.set_propagate_natural_height(true);
            scroll.set_child(Some(viewport.widget()));
            scroll.set_visible(false);
            body.append(&scroll);
            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let detach = gtk::Button::with_label("Detach terminal");
            controls.append(&detach);
            let rows = gtk::SpinButton::with_range(1.0, 120.0, 1.0);
            rows.set_value(24.0);
            rows.update_property(&[gtk::accessible::Property::Label("Terminal rows")]);
            let cols = gtk::SpinButton::with_range(1.0, 256.0, 1.0);
            cols.set_value(80.0);
            cols.update_property(&[gtk::accessible::Property::Label("Terminal columns")]);
            controls.append(&label("Rows"));
            controls.append(&rows);
            controls.append(&label("Columns"));
            controls.append(&cols);
            let resize = gtk::Button::with_label("Apply terminal size");
            controls.append(&resize);
            body.append(&controls);
            let paste = gtk::Button::with_label("Review clipboard paste");
            controls.append(&paste);
            let snapshot = gtk::Button::with_label("Snapshot visible text");
            snapshot.set_halign(gtk::Align::Start);
            body.append(&snapshot);
            let output_view = gtk::TextView::new();
            output_view.set_editable(false);
            output_view.set_cursor_visible(false);
            output_view.set_monospace(true);
            output_view.set_wrap_mode(gtk::WrapMode::None);
            output_view.update_property(&[gtk::accessible::Property::Label(
                "Project terminal visible text snapshot",
            )]);
            let output = output_view.buffer();
            let output_scroll = gtk::ScrolledWindow::new();
            output_scroll.set_min_content_height(120);
            output_scroll.set_max_content_height(200);
            output_scroll.set_propagate_natural_height(true);
            output_scroll.set_child(Some(&output_view));
            output_scroll.set_visible(false);
            body.append(&output_scroll);
            let model = state.clone();
            let buffer = output.clone();
            snapshot.connect_clicked(move |_| {
                let text = model
                    .borrow()
                    .frame()
                    .map(|frame| {
                        frame
                            .rows
                            .iter()
                            .map(|row| {
                                row.iter()
                                    .filter(|cell| cell.width != 0)
                                    .map(|cell| {
                                        if cell.rendition & jterm_gtk_view::RENDITION_CONCEALED != 0
                                        {
                                            " ".repeat(usize::from(cell.width))
                                        } else {
                                            cell.text.clone()
                                        }
                                    })
                                    .collect::<String>()
                                    .trim_end_matches(' ')
                                    .to_owned()
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                buffer.set_text(&text);
                output_scroll.set_visible(true);
            });
            let model = state.clone();
            let message = status.clone();
            paste.connect_clicked(move |button| {
                let Some(identity) = model
                    .borrow()
                    .frame()
                    .filter(|_| model.borrow().is_writable())
                    .map(|frame| (frame.session.clone(), frame.epoch))
                else {
                    return;
                };
                let parent = button.root().and_downcast::<gtk::Window>();
                let model = model.clone();
                let message = message.clone();
                button
                    .clipboard()
                    .read_text_async(None::<&gtk::gio::Cancellable>, move |result| {
                        let Ok(Some(text)) = result else {
                            return;
                        };
                        if text.is_empty() || text.len() > 4096 {
                            message.set_text("Paste must contain 1–4096 UTF-8 bytes.");
                            return;
                        }
                        let dialog = gtk::Window::builder()
                            .title("Review terminal paste")
                            .modal(true)
                            .default_width(520)
                            .default_height(260)
                            .build();
                        if let Some(parent) = parent.as_ref() {
                            dialog.set_transient_for(Some(parent));
                            dialog.set_destroy_with_parent(true);
                        }
                        let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
                        body.set_margin_top(12);
                        body.set_margin_bottom(12);
                        body.set_margin_start(12);
                        body.set_margin_end(12);
                        body.append(&label(
                            "Review the clipboard text before sending it to this terminal.",
                        ));
                        let preview = gtk::TextView::new();
                        preview.set_editable(false);
                        preview.set_monospace(true);
                        preview.set_wrap_mode(gtk::WrapMode::WordChar);
                        preview.buffer().set_text(
                            &jterm_core::review_input::safe_multiline_display(&text, 32768),
                        );
                        let scroll = gtk::ScrolledWindow::new();
                        scroll.set_vexpand(true);
                        scroll.set_child(Some(&preview));
                        body.append(&scroll);
                        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                        controls.set_halign(gtk::Align::End);
                        let cancel = gtk::Button::with_label("Cancel");
                        let send = gtk::Button::with_label("Send reviewed paste");
                        controls.append(&cancel);
                        controls.append(&send);
                        body.append(&controls);
                        dialog.set_child(Some(&body));
                        let weak = dialog.downgrade();
                        cancel.connect_clicked(move |_| {
                            if let Some(dialog) = weak.upgrade() {
                                dialog.close();
                            }
                        });
                        let weak = dialog.downgrade();
                        send.connect_clicked(move |_| {
                            let mut state = model.borrow_mut();
                            if state.is_writable()
                                && state.frame().is_some_and(|frame| {
                                    (frame.session.as_str(), frame.epoch)
                                        == (identity.0.as_str(), identity.1)
                                })
                            {
                                if let Err(error) = state.send(Operation::Paste {
                                    text: text.to_string(),
                                }) {
                                    message.set_text(&error);
                                }
                            }
                            drop(state);
                            if let Some(dialog) = weak.upgrade() {
                                dialog.close();
                            }
                        });
                        dialog.present();
                    });
            });
            let surface = Self {
                state,
                root,
                review,
                entries,
                status,
                detach,
                resize,
                paste,
                output,
                viewport,
                viewport_scroll: scroll,
                snapshot_signature: Rc::new(RefCell::new(String::new())),
                frame_signature: Rc::new(RefCell::new(String::new())),
            };
            let model = surface.state.clone();
            let viewport = surface.viewport.clone();
            let frame_signature = surface.frame_signature.clone();
            let snapshot_signature = surface.snapshot_signature.clone();
            let entries = surface.entries.clone();
            let output = surface.output.clone();
            surface.root.connect_changed(move |_| {
                model.borrow_mut().invalidate();
                viewport.clear();
                viewport.set_writable(false);
                frame_signature.borrow_mut().clear();
                snapshot_signature.borrow_mut().clear();
                output.set_text("");
                while let Some(child) = entries.first_child() {
                    entries.remove(&child);
                }
            });
            let model = surface.state.clone();
            let root = surface.root.clone();
            let viewport = surface.viewport.clone();
            let signature = surface.frame_signature.clone();
            let status = surface.status.clone();
            surface.review.connect_clicked(move |_| {
                viewport.clear();
                signature.borrow_mut().clear();
                if let Err(error) = model.borrow_mut().review(&root.text()) {
                    status.set_text(&error);
                }
            });
            let model = surface.state.clone();
            let viewport = surface.viewport.clone();
            let signature = surface.frame_signature.clone();
            let output = surface.output.clone();
            surface.detach.connect_clicked(move |_| {
                model.borrow_mut().detach();
                viewport.clear();
                signature.borrow_mut().clear();
                viewport.set_writable(false);
                output.set_text("");
            });
            let model = surface.state.clone();
            let status = surface.status.clone();
            surface.resize.connect_clicked(move |_| {
                if let Err(error) = model.borrow_mut().send(Operation::Resize {
                    rows: rows.value_as_int() as u16,
                    cols: cols.value_as_int() as u16,
                }) {
                    status.set_text(&error);
                }
            });
            surface
        }

        pub(super) fn sync(&self, host: Option<WorkspaceSshHost>) {
            let connected = host.is_some();
            let valid_root =
                jterm_core::agent_workspace::normalize_project_working_set_root(&self.root.text())
                    .is_ok();
            let mut state = self.state.borrow_mut();
            state.set_host(host);
            state.poll();
            if !connected {
                self.status
                    .set_text("Connect a verified Workspace host to review a project.");
            } else if let Some(status) = state.status() {
                self.status.set_text(status);
            } else if self.status.text().is_empty() {
                self.status
                    .set_text("Review a project on the connected host.");
            }
            self.review
                .set_sensitive(connected && valid_root && !state.is_busy() && !state.is_attached());
            self.detach.set_sensitive(state.is_attached());
            self.resize.set_sensitive(state.is_writable());
            self.paste.set_sensitive(state.is_writable());
            let writable = state.is_writable();
            let signature = state
                .snapshot()
                .map(|snapshot| format!("{}:{}", snapshot.root, snapshot.revision))
                .unwrap_or_default();
            if *self.snapshot_signature.borrow() != signature {
                *self.snapshot_signature.borrow_mut() = signature;
                self.output.set_text("");
                while let Some(child) = self.entries.first_child() {
                    self.entries.remove(&child);
                }
                if let Some(snapshot) = state.snapshot() {
                    if snapshot.truncated {
                        self.entries
                            .append(&label("More registered activity exists on the host."));
                    }
                    for entry in &snapshot.entries {
                        let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
                        row.append(&label(&entry.title));
                        row.append(&label(&format!(
                            "{} · {:?}",
                            match entry.kind {
                                ConversationKind::Cli => "Terminal",
                                _ => "Task",
                            },
                            entry.state
                        )));
                        if let Some(directory) = entry.cwd.as_ref().or(entry.worktree.as_ref()) {
                            row.append(&label(directory));
                        }
                        if entry.kind == ConversationKind::Cli
                            && entry.state == ProjectWorkingSetState::Running
                        {
                            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                            for (caption, attach) in [
                                ("View terminal screen", false),
                                ("Continue terminal here", true),
                            ] {
                                let button = gtk::Button::with_label(caption);
                                let model = self.state.clone();
                                let viewport = self.viewport.clone();
                                let scroll = self.viewport_scroll.clone();
                                let signature = self.frame_signature.clone();
                                let status = self.status.clone();
                                let output = self.output.clone();
                                let id = entry.conversation.clone();
                                let revision = snapshot.revision.clone();
                                button.connect_clicked(move |_| {
                                    viewport.clear();
                                    scroll.set_visible(true);
                                    signature.borrow_mut().clear();
                                    output.set_text("");
                                    let result = if attach {
                                        model.borrow_mut().attach(&id, &revision)
                                    } else {
                                        model.borrow_mut().preview(&id, &revision)
                                    };
                                    if let Err(error) = result {
                                        status.set_text(&error);
                                    }
                                    if attach {
                                        viewport.widget().grab_focus();
                                    }
                                });
                                controls.append(&button);
                            }
                            row.append(&controls);
                        }
                        self.entries.append(&row);
                    }
                }
            }
            set_buttons_sensitive(
                self.entries.upcast_ref(),
                !state.is_busy() && !state.is_attached(),
            );
            let attached = state.is_attached();
            let busy = state.is_busy();
            let has_frame = state.frame().is_some();
            let changed_frame = state.frame().and_then(|frame| {
                let signature = format!(
                    "{}:{}:{}:{}:{}",
                    frame.session, frame.epoch, frame.revision, frame.layout, attached
                );
                (*self.frame_signature.borrow() != signature).then(|| (signature, frame.clone()))
            });
            drop(state);
            self.viewport.set_writable(writable);
            self.viewport_scroll.set_visible(has_frame || busy);
            if let Some((signature, frame)) = changed_frame {
                *self.frame_signature.borrow_mut() = signature;
                let state = self.state.clone();
                let status = self.status.clone();
                let epoch = frame.epoch;
                let revision = frame.revision;
                let result = self.viewport.present(&frame, move || {
                    if attached {
                        if let Err(error) = state.borrow_mut().acknowledge(epoch, revision) {
                            status.set_text(&error);
                        }
                    }
                });
                if let Err(error) = result {
                    self.status.set_text(&error);
                }
            } else if !has_frame && !self.frame_signature.borrow().is_empty() {
                self.viewport.clear();
                self.frame_signature.borrow_mut().clear();
                self.output.set_text("");
            }
        }

        pub(super) fn disconnect(&self) {
            self.state.borrow_mut().set_host(None);
            self.clear();
        }

        fn clear(&self) {
            self.viewport.clear();
            self.viewport.set_writable(false);
            self.viewport_scroll.set_visible(false);
            self.snapshot_signature.borrow_mut().clear();
            self.frame_signature.borrow_mut().clear();
            while let Some(child) = self.entries.first_child() {
                self.entries.remove(&child);
            }
            self.detach.set_sensitive(false);
            self.resize.set_sensitive(false);
            self.paste.set_sensitive(false);
            self.output.set_text("");
        }
    }

    fn set_buttons_sensitive(root: &gtk::Widget, sensitive: bool) {
        if let Some(button) = root.downcast_ref::<gtk::Button>() {
            button.set_sensitive(sensitive);
        }
        let mut child = root.first_child();
        while let Some(widget) = child {
            set_buttons_sensitive(&widget, sensitive);
            child = widget.next_sibling();
        }
    }
}
