//! Persistent Relm4 AI chat sidebar.
//!
//! The component stays mounted beside the terminal stack. Its pure
//! [`ChatStore`] owns every chat while GTK renders only the selected one.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::prelude::*;

use super::ai_chat_store::{
    new_chat_store, restore_chat_store, ChatStatus, ChatStore, ChatStoreError, RequestToken,
    MAX_LIVE_MESSAGE_BYTES,
};
use crate::{ai, palette};

const CHAT_PAGE: &str = "chat";
const LIBRARY_PAGE: &str = "library";
const NEW_CHAT_LABEL: &str = "New chat";
const CLOSE_AI_PANEL_LABEL: &str = "Close AI panel";
const CLEAR_BLOCK_CONTEXT_LABEL: &str = "Clear selected Block context";
const BACK_TO_CONVERSATION_LABEL: &str = "Back to conversation";
// The recent-shell checkbox states its own consent, because the checkbox is
// only the inner, per-chat half of the gate. `ai_share_command_context` is the
// outer half, and when it is off the box says so rather than silently doing
// nothing — ember words the same withheld case inline, and forge/frost gate
// the identical control on the identical config flag.
const INCLUDE_RECENT_LABEL: &str = "Include recent shell context";
const INCLUDE_RECENT_WITHHELD_LABEL: &str = "Recent shell context is off";
const INCLUDE_RECENT_TOOLTIP: &str =
    "Attach the last five commands and exit codes to the next question";
const INCLUDE_RECENT_WITHHELD_TOOLTIP: &str = concat!(
    "No terminal content is sent. Set ai_share_command_context = true in ",
    "config.toml and reload the configuration to allow it.",
);
// The outer session JSON escapes this JSON string again. Keeping the inner
// value at 1 MiB leaves ample room below session.rs's 4 MiB hard limit.
const SESSION_SNAPSHOT_AI_BUDGET: usize = ai::SESSION_SNAPSHOT_AI_BUDGET;
/// A few pixels of tolerance so a viewport that rounds short of `upper` still
/// counts as "at the bottom".
const STREAM_FOLLOW_SLACK_PX: f64 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComposerKeyAction {
    Send,
    Newline,
    Proceed,
}

fn classify_composer_key(key: gtk::gdk::Key, state: gtk::gdk::ModifierType) -> ComposerKeyAction {
    use gtk::gdk::{Key, ModifierType};

    if !matches!(key, Key::Return | Key::KP_Enter) {
        return ComposerKeyAction::Proceed;
    }
    if state.contains(ModifierType::SHIFT_MASK) {
        ComposerKeyAction::Newline
    } else if state.intersects(
        ModifierType::ALT_MASK
            | ModifierType::SUPER_MASK
            | ModifierType::HYPER_MASK
            | ModifierType::META_MASK,
    ) {
        ComposerKeyAction::Proceed
    } else if state.contains(ModifierType::CONTROL_MASK) {
        ComposerKeyAction::Send
    } else {
        ComposerKeyAction::Newline
    }
}

pub(crate) struct AiPanelInit {
    pub(crate) redact_secrets: bool,
}

#[derive(Clone, Debug)]
struct RequestPayload {
    user_text: String,
    context: Option<ai::BlockContext>,
    restore_pending_as_draft: bool,
}

/// Authorization can return after the user has switched chats or
/// revoked consent. A pending question can lose access, never gain it.
struct PendingQuestion {
    chat_id: u64,
    payload: RequestPayload,
    clear_composer: bool,
    include_recent: bool,
}

#[derive(Clone)]
struct PendingHandoffDraft {
    body: String,
    source_chat: u64,
    source_draft: String,
    source_input_epoch: u64,
}
impl PendingHandoffDraft {
    fn may_activate(
        &self,
        chat: u64,
        draft: &str,
        input_epoch: u64,
        navigation_current: bool,
        view_owns_focus: bool,
    ) -> bool {
        navigation_current
            && view_owns_focus
            && self.source_chat == chat
            && self.source_draft == draft
            && self.source_input_epoch == input_epoch
    }
}
fn handoff_view_owns_focus(root: &impl IsA<gtk::Widget>) -> bool {
    let root = root.as_ref();
    let Some(window) = root.root().and_downcast::<gtk::Window>() else {
        return false;
    };
    root.is_mapped()
        && window.is_active()
        && gtk::prelude::RootExt::focus(&window)
            .is_none_or(|focus| focus == *root || focus.is_ancestor(root))
}

/// A confirmation belongs to one selection lifetime, even across same-ID restores.
#[derive(Clone, Debug)]
pub(crate) struct DeleteConfirmation {
    chat_id: u64,
    epoch: Rc<()>,
}

#[derive(Debug)]
pub(crate) enum AiPanelMsg {
    Open {
        history_path: Option<String>,
        client: ai::AiClient,
        stream: bool,
        redact_secrets: bool,
        /// `ai_enabled && ai_share_command_context`, resolved by the caller
        /// exactly as the Codex/agent path resolves it in `agent_task_ui`.
        share_command_context: bool,
        initial_context: Option<(ai::BlockContext, ai::BlockAiIntent)>,
    },
    Restore(String),
    WorkspacePoll,
    SharedReload,
    SharedHistory,
    SharedMutation(jterm_core::agent_workspace::WorkspaceCommand),
    OpenShared(jterm_core::agent_workspace::ConversationId),
    SetHistoryAccess {
        history_path: Option<String>,
        share_command_context: bool,
    },
    SetStream(bool),
    SetRedactSecrets(bool),
    Ask,
    Stop,
    Retry,
    Delta {
        token: RequestToken,
        text: String,
    },
    Result {
        token: RequestToken,
        result: Result<String, String>,
    },
    DraftChanged(String),
    PublishDraft(u64),
    NewChat,
    NewDraft(String),
    SelectChat(u64),
    SearchChanged(String),
    ShowLibrary,
    ShowChat,
    Rename(String),
    ToggleArchive,
    Delete,
    DeleteConfirmed(DeleteConfirmation),
    ClearContext,
    IncludeRecent(u64, bool),
    CopyFocused,
    PasteFocused,
    Close,
}

#[derive(Debug)]
pub(crate) enum AiPanelOutput {
    SnapshotChanged(String),
    CloseRequested,
}

/// A navigation request may complete after another conversation or surface is
/// selected. Only its exact reply may move focus into the visible composer.
enum NavigationFocus {
    Shared(jterm_core::agent_workspace::ConversationId),
    New(u64),
}

pub(crate) struct AiPanelModel {
    history_path: Option<String>,
    client: Option<ai::AiClient>,
    stream: bool,
    redact_secrets: bool,
    /// The panel is not allowed to read the shell history file until the user
    /// has opted in. It starts closed so a panel that was never opened — or
    /// opened by a build that forgot to pass the flag — cannot leak anything.
    share_command_context: bool,
    store: ChatStore,
    shared: crate::workspace_chats::SharedChats,
    pending_shared: HashMap<u64, PendingQuestion>,
    pending_new_context: HashMap<u64, RequestPayload>,
    pending_new_drafts: HashMap<u64, PendingHandoffDraft>,
    handoff_input_epoch: Rc<Cell<u64>>,
    handoff_rendering: Rc<Cell<bool>>,
    navigation_focus: Option<NavigationFocus>,
    earlier_history: HashMap<u64, String>,
    scroll_owner: Rc<Cell<u64>>,
    scroll_positions: HashMap<u64, f64>,
    requests: HashMap<RequestToken, ai::AiHandle>,
    retry_payloads: HashMap<u64, RequestPayload>,
    conversation_systems: HashMap<u64, String>,
    include_recent: HashMap<u64, bool>,
    recent_owner: Rc<Cell<Option<u64>>>,
    search: String,
    draft_generation: u64,
    delete_epoch: Rc<()>,
    rendering: bool,
    /// How many bytes of `active_partial()` the transcript buffer already
    /// shows. Streaming splices only the bytes past this offset instead of
    /// rebuilding the buffer per fragment.
    rendered_partial_bytes: usize,
    /// One pending idle scroll at a time. A fast stream used to queue one
    /// callback per SSE fragment; they all scroll to the same place.
    scroll_queued: Rc<Cell<bool>>,
}

#[relm4::component(pub(crate))]
impl Component for AiPanelModel {
    type Init = AiPanelInit;
    type Input = AiPanelMsg;
    type Output = AiPanelOutput;
    type CommandOutput = ();

    view! {
        root = gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_width_request: 280,
            set_hexpand: true,
            set_vexpand: true,
            add_css_class: "ai-panel",

            gtk::Box {
                set_orientation: gtk::Orientation::Horizontal,
                set_spacing: 4,
                add_css_class: "ai-panel-topbar",

                gtk::Button {
                    set_label: "Chats",
                        set_visible: false,
                    add_css_class: "flat",
                    set_tooltip_text: Some("Browse saved and archived chats"),
                    connect_clicked => AiPanelMsg::ShowLibrary,
                },

                #[name(title_entry)]
                gtk::Entry {
                    set_hexpand: true,
                    // The title flexes inside the retained 306px inspector.
                    set_width_chars: 1,
                    set_tooltip_text: Some("Rename this chat"),
                    connect_changed[sender] => move |entry| {
                        sender.input(AiPanelMsg::Rename(entry.text().to_string()));
                    },
                },

                gtk::Button {
                    set_label: "Earlier",
                    add_css_class: "flat",
                    set_tooltip_text: Some("Load earlier saved messages without expanding provider context"),
                    connect_clicked => AiPanelMsg::SharedHistory,
                },
                gtk::Button {
                    set_icon_name: "view-refresh-symbolic",
                    add_css_class: "flat",
                    set_tooltip_text: Some("Reload shared history and keep the local draft"),
                    connect_clicked => AiPanelMsg::SharedReload,
                },
                gtk::Button {
                    set_icon_name: "list-add-symbolic",
                    add_css_class: "flat",
                    set_tooltip_text: Some("New chat"),
                    update_property: &[
                        gtk::accessible::Property::Label(NEW_CHAT_LABEL),
                    ],
                    connect_clicked => AiPanelMsg::NewChat,
                },

                gtk::Button {
                    set_icon_name: "window-close-symbolic",
                    add_css_class: "flat",
                    set_tooltip_text: Some("Close AI panel"),
                    update_property: &[
                        gtk::accessible::Property::Label(CLOSE_AI_PANEL_LABEL),
                    ],
                    connect_clicked => AiPanelMsg::Close,
                },
            },

            #[name(page_stack)]
            gtk::Stack {
                set_hexpand: true,
                set_hhomogeneous: false,
                set_vexpand: true,

                add_named[Some(CHAT_PAGE)] = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 6,
                    set_margin_all: 8,

                    #[name(context_row)]
                    gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        set_spacing: 6,
                        set_visible: false,
                        add_css_class: "ai-panel-context-pill",

                        #[name(context_label)]
                        gtk::Label {
                            set_halign: gtk::Align::Start,
                            set_hexpand: true,
                            set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                            add_css_class: "dim-label",
                        },

                        gtk::Button {
                            set_icon_name: "edit-clear-symbolic",
                            add_css_class: "flat",
                            set_tooltip_text: Some("Clear selected Block context"),
                            update_property: &[
                                gtk::accessible::Property::Label(CLEAR_BLOCK_CONTEXT_LABEL),
                            ],
                            connect_clicked => AiPanelMsg::ClearContext,
                        },
                    },

                    gtk::ScrolledWindow {
                        set_hexpand: true,
                        set_vexpand: true,
                        set_policy: (gtk::PolicyType::Never, gtk::PolicyType::Automatic),

                        #[name(transcript)]
                        gtk::TextView {
                            set_editable: false,
                            set_cursor_visible: false,
                            set_wrap_mode: gtk::WrapMode::WordChar,
                            set_left_margin: 6,
                            set_right_margin: 6,
                            set_top_margin: 4,
                            set_bottom_margin: 6,
                            add_css_class: "ai-explain-body",
                        },
                    },

                    #[name(include_recent)]
                    gtk::CheckButton {
                        set_label: Some(INCLUDE_RECENT_LABEL),
                        // `render_all` owns the real state; starting inactive
                        // means the box never claims to be sharing before the
                        // consent flag has been read.
                        set_active: false,
                        set_sensitive: false,
                    },

                    #[name(composer_scroll)]
                    gtk::ScrolledWindow {
                        set_hexpand: true,
                        set_min_content_height: 104,
                        set_max_content_height: 220,

                        #[name(composer)]
                        gtk::TextView {
                            set_wrap_mode: gtk::WrapMode::WordChar,
                            set_height_request: 104,
                            set_left_margin: 8,
                            set_right_margin: 8,
                            set_top_margin: 6,
                            set_bottom_margin: 6,
                            add_css_class: "ai-panel-entry",
                        },
                    },

                    gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        set_spacing: 6,

                        #[name(spinner)]
                        gtk::Spinner {
                            set_visible: false,
                        },

                        #[name(status)]
                        gtk::Label {
                            set_halign: gtk::Align::Start,
                            set_hexpand: true,
                            set_wrap: true,
                            set_xalign: 0.0,
                            set_selectable: true,
                            add_css_class: "dim-label",
                        },

                        #[name(retry_button)]
                        gtk::Button {
                            set_label: "Retry",
                            set_visible: false,
                            connect_clicked => AiPanelMsg::Retry,
                        },

                        #[name(stop_button)]
                        gtk::Button {
                            set_label: "Stop",
                            set_visible: false,
                            add_css_class: "destructive-action",
                            connect_clicked => AiPanelMsg::Stop,
                        },

                        #[name(send_button)]
                        gtk::Button {
                            set_label: "Send",
                            set_tooltip_text: Some(
                                "Send (Ctrl+Enter) · New line (Enter)"
                            ),
                            add_css_class: "suggested-action",
                            connect_clicked => AiPanelMsg::Ask,
                        },
                    },

                    gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        set_spacing: 4,

                        #[name(archive_button)]
                        gtk::Button {
                            set_label: "Archive",
                            add_css_class: "flat",
                            connect_clicked => AiPanelMsg::ToggleArchive,
                        },

                        gtk::Button {
                            set_label: "Delete",
                            add_css_class: "flat",
                            add_css_class: "destructive-action",
                            connect_clicked => AiPanelMsg::Delete,
                        },
                    },
                },

                add_named[Some(LIBRARY_PAGE)] = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 6,
                    set_margin_all: 8,

                    gtk::Box {
                        set_orientation: gtk::Orientation::Horizontal,
                        set_spacing: 6,

                        gtk::Button {
                            set_icon_name: "go-previous-symbolic",
                            add_css_class: "flat",
                            set_tooltip_text: Some("Back to conversation"),
                            update_property: &[
                                gtk::accessible::Property::Label(BACK_TO_CONVERSATION_LABEL),
                            ],
                            connect_clicked => AiPanelMsg::ShowChat,
                        },

                        #[name(search)]
                        gtk::SearchEntry {
                            set_hexpand: true,
                            set_placeholder_text: Some("Search chats"),
                            connect_search_changed[sender] => move |entry| {
                                sender.input(AiPanelMsg::SearchChanged(entry.text().to_string()));
                            },
                        },
                    },

                    gtk::ScrolledWindow {
                        set_hexpand: true,
                        set_vexpand: true,

                        #[name(chat_list)]
                        gtk::ListBox {
                            set_selection_mode: gtk::SelectionMode::None,
                            add_css_class: "boxed-list",
                        },
                    },
                },
            },
        }
    }

    fn init(
        init: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Self {
            history_path: None,
            client: None,
            stream: true,
            redact_secrets: init.redact_secrets,
            share_command_context: false,
            store: new_chat_store(),
            shared: crate::workspace_chats::SharedChats::new(format!(
                "anvil:{}",
                crate::session::state_file_path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| format!("window-{}", std::process::id()))
            )),
            pending_shared: HashMap::new(),
            pending_new_context: HashMap::new(),
            pending_new_drafts: HashMap::new(),
            handoff_input_epoch: Rc::new(Cell::new(0)),
            handoff_rendering: Rc::new(Cell::new(false)),
            navigation_focus: None,
            earlier_history: HashMap::new(),
            scroll_owner: Rc::new(Cell::new(0)),
            scroll_positions: HashMap::new(),
            requests: HashMap::new(),
            retry_payloads: HashMap::new(),
            conversation_systems: HashMap::new(),
            include_recent: HashMap::new(),
            recent_owner: Rc::new(Cell::new(None)),
            search: String::new(),
            draft_generation: 0,
            delete_epoch: Rc::new(()),
            rendering: false,
            rendered_partial_bytes: 0,
            scroll_queued: Rc::new(Cell::new(false)),
        };
        let widgets = view_output!();
        crate::composer_geometry::install(&widgets.composer, &widgets.composer_scroll, 104, 220);
        widgets.status.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        // Consent is truthful and readable without setting the entire panel's
        // minimum width to the length of this status sentence.
        if let Some(label) = widgets.include_recent.child().and_downcast::<gtk::Label>() {
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_xalign(0.0);
        }

        {
            let sender = sender.clone();
            let input_epoch = model.handoff_input_epoch.clone();
            let programmatic = model.handoff_rendering.clone();
            widgets.composer.buffer().connect_changed(move |buffer| {
                if !programmatic.get() {
                    input_epoch.set(input_epoch.get().wrapping_add(1));
                }
                let (start, end) = buffer.bounds();
                sender.input(AiPanelMsg::DraftChanged(
                    buffer.text(&start, &end, true).to_string(),
                ));
            });
        }
        {
            let key = gtk::EventControllerKey::new();
            key.set_propagation_phase(gtk::PropagationPhase::Capture);
            let sender = sender.clone();
            let composer = widgets.composer.clone();
            let input_epoch = model.handoff_input_epoch.clone();
            key.connect_key_pressed(move |controller, key, _, state| {
                // Synchronous ownership precedes IME filtering and async host replies.
                input_epoch.set(input_epoch.get().wrapping_add(1));
                let action = classify_composer_key(key, state);
                if action != ComposerKeyAction::Proceed {
                    if let Some(event) = controller.current_event() {
                        // An active IME candidate owns Enter before the chat
                        // composer can interpret it as Send or Newline.
                        if composer.im_context_filter_keypress(&event) {
                            return gtk::glib::Propagation::Stop;
                        }
                    }
                }
                match action {
                    ComposerKeyAction::Send => {
                        sender.input(AiPanelMsg::Ask);
                        gtk::glib::Propagation::Stop
                    }
                    ComposerKeyAction::Newline | ComposerKeyAction::Proceed => {
                        gtk::glib::Propagation::Proceed
                    }
                }
            });
            widgets.composer.add_controller(key);
        }
        {
            let sender = sender.clone();
            let owner = model.recent_owner.clone();
            widgets.include_recent.connect_toggled(move |button| {
                if let Some(id) = owner.get() {
                    sender.input(AiPanelMsg::IncludeRecent(id, button.is_active()));
                }
            });
        }

        let pointer = gtk::GestureClick::new();
        pointer.set_propagation_phase(gtk::PropagationPhase::Capture);
        let input_epoch = model.handoff_input_epoch.clone();
        pointer
            .connect_pressed(move |_, _, _, _| input_epoch.set(input_epoch.get().wrapping_add(1)));
        widgets.composer.add_controller(pointer);
        let mut parts = ComponentParts { model, widgets };
        parts.model.render_all(&mut parts.widgets, &sender);
        parts
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match msg {
            AiPanelMsg::Open {
                history_path,
                client,
                stream,
                redact_secrets,
                share_command_context,
                initial_context,
            } => {
                self.shared.retire_navigation();
                self.navigation_focus = None;
                self.set_history_access(history_path, share_command_context);
                self.client = Some(client);
                self.set_stream(stream);
                self.set_redact_secrets(redact_secrets);
                widgets.page_stack.set_visible_child_name(CHAT_PAGE);
                if let Some((context, intent)) = initial_context {
                    let prompt = ai::seeded_block_question(intent, context.exit_code);
                    let payload = RequestPayload {
                        user_text: prompt.into(),
                        context: Some(context),
                        restore_pending_as_draft: false,
                    };
                    if self.store.active_archived() {
                        match self.shared.create() {
                            Ok(request) => {
                                self.pending_new_context.insert(request, payload);
                            }
                            Err(error) => widgets.status.set_label(&error),
                        }
                    } else if !self.store.is_active_busy() {
                        self.start_request(widgets, &sender, payload, false);
                    }
                }
                self.render_all(widgets, &sender);
                widgets.composer.grab_focus();
            }
            AiPanelMsg::SetHistoryAccess {
                history_path,
                share_command_context,
            } => {
                self.set_history_access(history_path, share_command_context);
                // Leave the draft, selection and scroll position untouched.
                self.render_recent_access(widgets);
            }
            AiPanelMsg::SetStream(enabled) => self.set_stream(enabled),
            AiPanelMsg::SetRedactSecrets(enabled) => {
                self.set_redact_secrets(enabled);
                self.publish_snapshot(widgets, &sender);
            }
            AiPanelMsg::Restore(encoded) => match ai::ConversationSnapshot::from_json(&encoded) {
                Ok(snapshot) => {
                    self.navigation_focus = None;
                    self.cancel_all();
                    self.restore_chats(snapshot);
                    self.retry_payloads.clear();
                    self.conversation_systems.clear();
                    self.render_all(widgets, &sender);
                }
                Err(error) => {
                    widgets
                        .status
                        .set_label(&format!("Saved AI chats were not restored: {error}"));
                }
            },
            AiPanelMsg::SharedMutation(command) => {
                if let Err(error) = self.shared.mutation(command) {
                    widgets.status.set_label(&error);
                }
            }
            AiPanelMsg::SharedReload => {
                if let Err(error) = self.shared.reload(self.store.active_id()) {
                    widgets.status.set_label(&error);
                }
            }
            AiPanelMsg::SharedHistory => {
                if let Err(error) = self.shared.history(self.store.active_id()) {
                    widgets.status.set_label(&error);
                }
            }
            AiPanelMsg::OpenShared(id) => {
                self.navigation_focus = Some(NavigationFocus::Shared(id.clone()));
                match self.shared.open(id) {
                    Ok(Some(id)) => sender.input(AiPanelMsg::SelectChat(id)),
                    Ok(None) => widgets.status.set_label("Opening conversation…"),
                    Err(error) => {
                        self.navigation_focus = None;
                        widgets.status.set_label(&error);
                    }
                }
            }
            AiPanelMsg::WorkspacePoll => {
                for event in self.shared.poll(&mut self.store, self.redact_secrets) {
                    match event {
                        crate::workspace_chats::Event::Created { request, chat_id } => {
                            let focus = matches!(self.navigation_focus,
                                Some(NavigationFocus::New(pending)) if pending == request);
                            if focus {
                                self.navigation_focus = None;
                            }
                            self.invalidate_delete_confirmation();
                            let handoff = self.pending_new_drafts.remove(&request);
                            let activate_handoff = handoff.as_ref().is_some_and(|draft| {
                                draft.may_activate(
                                    self.store.active_id(),
                                    self.store.active_draft(),
                                    self.handoff_input_epoch.get(),
                                    focus,
                                    handoff_view_owns_focus(root),
                                )
                            });
                            let background_handoff = handoff.is_some() && !activate_handoff;
                            let mut draft_conflict = false;
                            if let Some(draft) = handoff {
                                if self.store.chat_draft(chat_id).is_some_and(str::is_empty) {
                                    self.store.set_chat_draft(chat_id, draft.body);
                                } else {
                                    draft_conflict = true;
                                }
                                if activate_handoff {
                                    self.store.select_chat(chat_id);
                                }
                            }
                            if let Some(payload) = self.pending_new_context.remove(&request) {
                                self.start_request_for_chat(chat_id, widgets, payload, false);
                            }
                            if !background_handoff {
                                self.render_all(widgets, &sender);
                            } else {
                                self.refresh_library(&widgets.chat_list, &sender);
                            }
                            self.publish_snapshot(widgets, &sender);
                            if background_handoff && !draft_conflict {
                                widgets.status.set_label("Handoff draft created in the conversation list. Your current input and selection are retained.");
                            }
                            if draft_conflict {
                                widgets.status.set_label("The new conversation already has a draft. The handoff remains available in its source context; no text was overwritten.");
                            }
                            if !background_handoff
                                && focus
                                && self.store.active_id() == chat_id
                                && root.is_mapped()
                            {
                                widgets.page_stack.set_visible_child_name(CHAT_PAGE);
                                widgets.composer.grab_focus();
                            }
                        }
                        crate::workspace_chats::Event::Refreshed => {
                            self.render_all(widgets, &sender);
                            self.publish_snapshot(widgets, &sender);
                        }
                        crate::workspace_chats::Event::Opened(id) => {
                            let focus = matches!(self.navigation_focus.as_ref(),
                                Some(NavigationFocus::Shared(pending))
                                    if self.shared.local_id(pending) == Some(id));
                            if focus {
                                self.navigation_focus = None;
                            }
                            if let Some(job) = self.shared.hosted_job(id) {
                                if let Ok(token) = self.store.observe_turn(id, job.user_text) {
                                    self.observe_hosted(
                                        token,
                                        jterm_core::agent_workspace::ApiRequest::Observe {
                                            id: job.id,
                                            epoch: job.epoch,
                                            view: uuid::Uuid::new_v4().to_string(),
                                        },
                                        &sender,
                                    );
                                }
                            }
                            self.invalidate_delete_confirmation();
                            self.render_all(widgets, &sender);
                            self.publish_snapshot(widgets, &sender);
                            if focus && self.store.active_id() == id && root.is_mapped() {
                                widgets.page_stack.set_visible_child_name(CHAT_PAGE);
                                widgets.composer.grab_focus();
                            }
                        }
                        crate::workspace_chats::Event::Authorized {
                            request,
                            chat_id,
                            receipt,
                        } => {
                            let Some(mut question) = self.pending_shared.remove(&request) else {
                                self.shared.reject_receipt(chat_id, receipt);
                                continue;
                            };
                            let active = self.store.active_id();
                            if question.chat_id != chat_id
                                || (active != chat_id && !self.store.select_chat(chat_id))
                            {
                                self.shared.reject_receipt(chat_id, receipt);
                                continue;
                            }
                            let draft = if self.redact_secrets {
                                jterm_core::redact::redact_secrets(self.store.active_draft())
                            } else {
                                self.store.active_draft().to_string()
                            };
                            question.clear_composer &=
                                draft.trim() == question.payload.user_text.trim();
                            if !self.start_request_authorized(
                                widgets,
                                &sender,
                                question,
                                receipt.clone(),
                            ) {
                                self.shared.reject_receipt(chat_id, receipt);
                            }
                            self.store.select_chat(active);
                            self.render_all(widgets, &sender);
                        }
                        crate::workspace_chats::Event::Rejected { request, message } => {
                            self.pending_shared.remove(&request);
                            widgets.status.set_label(&message);
                        }
                        crate::workspace_chats::Event::CreateRejected { request, message } => {
                            self.pending_new_drafts.remove(&request);
                            self.pending_new_context.remove(&request);
                            if matches!(self.navigation_focus, Some(NavigationFocus::New(pending)) if pending == request)
                            {
                                self.navigation_focus = None;
                            }
                            widgets.status.set_label(&message);
                        }
                        crate::workspace_chats::Event::Deleted(id) => {
                            let active = self.store.active_id();
                            if active == id || self.store.select_chat(id) {
                                let _ = self.store.delete_active();
                            }
                            if active != id {
                                self.store.select_chat(active);
                            }
                            self.earlier_history.remove(&id);
                            self.retry_payloads.remove(&id);
                            self.conversation_systems.remove(&id);
                            self.invalidate_delete_confirmation();
                            self.render_all(widgets, &sender);
                            self.publish_snapshot(widgets, &sender);
                        }
                        crate::workspace_chats::Event::Earlier { chat_id, text } => {
                            if !self.shared.append_earlier_history(
                                &mut self.earlier_history,
                                chat_id,
                                text,
                            ) {
                                continue;
                            }
                            if self.store.active_id() == chat_id {
                                self.render_transcript(widgets);
                                let view = widgets.transcript.clone();
                                gtk::glib::idle_add_local_once(move || {
                                    let mut start = view.buffer().start_iter();
                                    view.scroll_to_iter(&mut start, 0.0, false, 0.0, 0.0);
                                });
                            }
                        }
                        crate::workspace_chats::Event::Error(error) => {
                            if !self.store.is_active_busy() {
                                widgets
                                    .status
                                    .set_label(&format!("Shared workspace: {error}"));
                            }
                        }
                    }
                }
            }
            AiPanelMsg::Ask => {
                if self.store.is_active_busy() {
                    return;
                }
                let text = text_view_text(&widgets.composer);
                let text = text.trim().to_string();
                self.start_request(
                    widgets,
                    &sender,
                    RequestPayload {
                        user_text: text,
                        context: None,
                        restore_pending_as_draft: true,
                    },
                    true,
                );
            }
            AiPanelMsg::Stop => {
                let Some(token) = self.store.active_request_token() else {
                    return;
                };
                let Some(handle) = self.requests.get(&token) else {
                    return;
                };
                handle.cancel();
                widgets
                    .status
                    .set_label("Stopping the background response…");
                self.render_all(widgets, &sender);
                self.publish_snapshot(widgets, &sender);
            }
            AiPanelMsg::Retry => {
                let id = self.store.active_id();
                let Some(payload) = self.retry_payloads.get(&id).cloned() else {
                    return;
                };
                let remaining =
                    draft_without_retry_message(&payload.user_text, self.store.active_draft());
                let original = self.store.active_draft().to_string();
                self.store.set_active_draft(remaining);
                if !self.start_request(widgets, &sender, payload, false) {
                    self.store.set_active_draft(original);
                    self.render_all(widgets, &sender);
                }
            }
            AiPanelMsg::Delta { token, text } => {
                let append_only = text.starts_with(self.store.active_partial());
                if self.store.replace_partial(token, &text) == Some(true) {
                    if append_only {
                        self.append_stream_text(widgets);
                    } else {
                        self.render_transcript(widgets);
                    }
                }
            }
            AiPanelMsg::Result { token, result } => {
                if self.requests.remove(&token).is_none() {
                    return;
                }
                let keep_failed_partial = result.is_err()
                    && self.store.active_request_token() == Some(token)
                    && !self.store.active_partial().is_empty();
                match result {
                    Ok(answer) => {
                        if self.store.complete_success(token, answer).is_some() {
                            let _ = self.shared.hosted_finished(token);
                            self.retry_payloads.remove(&token.chat_id);
                        } else {
                            let _ = self.shared.hosted_finished(token);
                        }
                    }
                    Err(error) => {
                        let _ = self.shared.hosted_finished(token);
                        let error = crate::review_input::safe_inline_display(&error, 2 * 1024);
                        let _ = self
                            .store
                            .complete_error(token, format!("AI error: {error}"));
                    }
                }
                if keep_failed_partial {
                    // Preserve the streamed evidence already visible. The
                    // durable store has rolled the failed turn back into the
                    // draft; switching chats or retrying rematerializes from
                    // that authoritative state and removes this transient row.
                    self.rendering = true;
                    self.handoff_rendering.set(true);
                    widgets
                        .composer
                        .buffer()
                        .set_text(self.store.active_draft());
                    self.rendering = false;
                    self.handoff_rendering.set(false);
                    self.render_context(widgets);
                    self.render_status(widgets);
                    self.refresh_library(&widgets.chat_list, &sender);
                } else {
                    self.render_all(widgets, &sender);
                }
                self.publish_snapshot(widgets, &sender);
            }
            AiPanelMsg::DraftChanged(draft) => {
                if self.rendering || !self.store.set_active_draft(draft) {
                    return;
                }
                self.draft_generation = self.draft_generation.wrapping_add(1);
                let generation = self.draft_generation;
                let sender = sender.clone();
                gtk::glib::timeout_add_local_once(
                    std::time::Duration::from_millis(250),
                    move || sender.input(AiPanelMsg::PublishDraft(generation)),
                );
            }
            AiPanelMsg::PublishDraft(generation) => {
                if generation == self.draft_generation {
                    self.publish_snapshot(widgets, &sender);
                    self.refresh_library(&widgets.chat_list, &sender);
                }
            }
            AiPanelMsg::NewDraft(draft) => {
                if draft.len() > MAX_LIVE_MESSAGE_BYTES {
                    widgets.status.set_label("This handoff is larger than the API draft limit. Edit it in the source context before creating a draft.");
                } else {
                    self.navigation_focus = None;
                    match self.shared.create_inactive() {
                        Ok(request) => {
                            self.pending_new_drafts.insert(
                                request,
                                PendingHandoffDraft {
                                    body: draft,
                                    source_chat: self.store.active_id(),
                                    source_draft: self.store.active_draft().into(),
                                    source_input_epoch: self.handoff_input_epoch.get(),
                                },
                            );
                            self.navigation_focus = Some(NavigationFocus::New(request));
                        }
                        Err(error) => widgets.status.set_label(&error),
                    }
                }
            }
            AiPanelMsg::NewChat => {
                self.navigation_focus = None;
                match self.shared.create() {
                    Ok(request) => self.navigation_focus = Some(NavigationFocus::New(request)),
                    Err(error) => widgets.status.set_label(&error),
                }
            }
            AiPanelMsg::SelectChat(id) => {
                self.navigation_focus = None;
                if self.select_chat(id) {
                    self.render_all(widgets, &sender);
                    self.publish_snapshot(widgets, &sender);
                }
                widgets.page_stack.set_visible_child_name(CHAT_PAGE);
                // Re-selecting the current chat is also a successful navigation.
                // Reading its history/draft does not require a provider client.
                if self.store.active_id() == id && root.is_mapped() {
                    widgets.composer.grab_focus();
                }
            }
            AiPanelMsg::SearchChanged(query) => {
                self.search = query.chars().take(1_024).collect();
                self.refresh_library(&widgets.chat_list, &sender);
            }
            AiPanelMsg::ShowLibrary => {
                self.shared.retire_navigation();
                self.navigation_focus = None;
                self.refresh_library(&widgets.chat_list, &sender);
                widgets.page_stack.set_visible_child_name(LIBRARY_PAGE);
                widgets.search.grab_focus();
            }
            AiPanelMsg::ShowChat => {
                self.shared.retire_navigation();
                widgets.page_stack.set_visible_child_name(CHAT_PAGE);
            }
            AiPanelMsg::Rename(title) => {
                if !self.rendering && self.store.rename_active(&title) {
                    self.refresh_library(&widgets.chat_list, &sender);
                    self.publish_snapshot(widgets, &sender);
                }
            }
            AiPanelMsg::ToggleArchive => match self.toggle_archive() {
                Ok(_) => {
                    self.render_all(widgets, &sender);
                    self.publish_snapshot(widgets, &sender);
                }
                Err(ChatStoreError::Busy) => {
                    widgets
                        .status
                        .set_label("Stop this response before archiving the chat.");
                }
                // Archiving the last writable chat needs a replacement, and a
                // full library has no room for one. The store refuses before
                // mutating, so the chat is still writable here.
                Err(ChatStoreError::LimitReached) => widgets.status.set_label(&format!(
                    "{} chats are already saved. Delete one before archiving this chat.",
                    ai::MAX_PERSISTED_CHATS
                )),
                Err(_) => {}
            },
            AiPanelMsg::Delete => {
                let confirmation = self.delete_confirmation();
                let title =
                    crate::review_input::safe_inline_display(self.store.active_title(), 1_024);
                let dialog = adw::AlertDialog::new(
                    Some("Delete this chat?"),
                    Some(&format!(
                        "“{title}” and its saved messages will be permanently removed."
                    )),
                );
                dialog.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
                let sender = sender.clone();
                dialog.connect_response(None, move |_, response| {
                    if response == "delete" {
                        sender.input(AiPanelMsg::DeleteConfirmed(confirmation.clone()));
                    }
                });
                dialog.present(Some(root));
            }
            AiPanelMsg::DeleteConfirmed(confirmation) => {
                if confirmation.chat_id == self.store.active_id()
                    && Rc::ptr_eq(&confirmation.epoch, &self.delete_epoch)
                {
                    match self.shared.delete(confirmation.chat_id) {
                        Ok(true) => {
                            self.shared.retire_navigation();
                            self.invalidate_delete_confirmation();
                            widgets
                                .status
                                .set_label("Deleting the shared conversation…");
                            return;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            widgets.status.set_label(&error);
                            return;
                        }
                    }
                }
                match self.delete_confirmed(confirmation) {
                    Ok(Some(_)) => {
                        self.render_all(widgets, &sender);
                        self.publish_snapshot(widgets, &sender);
                    }
                    Ok(None) => widgets
                        .status
                        .set_label("The selected chat changed. Request deletion again."),
                    Err(ChatStoreError::Busy) => {
                        widgets
                            .status
                            .set_label("Stop this response before deleting the chat.");
                    }
                    Err(_) => {}
                }
            }
            AiPanelMsg::ClearContext => match self.store.clear_active_context() {
                Ok(changed) => {
                    if let Some(payload) = self.retry_payloads.get_mut(&self.store.active_id()) {
                        payload.context = None;
                    }
                    self.render_context(widgets);
                    if changed {
                        self.publish_snapshot(widgets, &sender);
                    }
                }
                Err(ChatStoreError::Busy) => {
                    widgets
                        .status
                        .set_label("Stop this response before clearing its context.");
                }
                Err(_) => {}
            },
            AiPanelMsg::IncludeRecent(id, enabled) => self.set_recent_preference(id, enabled),
            AiPanelMsg::CopyFocused => copy_focused_selection(widgets),
            AiPanelMsg::PasteFocused => {
                paste_focused_text(widgets, self.store.active_archived());
            }
            AiPanelMsg::Close => {
                self.shared.retire_navigation();
                self.navigation_focus = None;
                self.publish_snapshot(widgets, &sender);
                let _ = sender.output(AiPanelOutput::CloseRequested);
            }
        }
    }
}

fn editable_text_delegate(editable: &impl IsA<gtk::Editable>) -> Option<gtk::Text> {
    editable.delegate()?.downcast::<gtk::Text>().ok()
}

fn editable_has_focus(editable: &(impl IsA<gtk::Editable> + IsA<gtk::Widget>)) -> bool {
    editable.has_focus() || editable_text_delegate(editable).is_some_and(|text| text.has_focus())
}

fn copy_focused_selection(widgets: &AiPanelModelWidgets) {
    if editable_has_focus(&widgets.title_entry) {
        if let Some(text) = editable_text_delegate(&widgets.title_entry) {
            text.emit_copy_clipboard();
        }
        return;
    }
    if editable_has_focus(&widgets.search) {
        if let Some(text) = editable_text_delegate(&widgets.search) {
            text.emit_copy_clipboard();
        }
        return;
    }
    if widgets.composer.has_focus() {
        widgets.composer.emit_copy_clipboard();
    } else if widgets.transcript.has_focus() {
        widgets.transcript.emit_copy_clipboard();
    } else if widgets.status.has_focus() {
        widgets.status.emit_copy_clipboard();
    }
}

fn paste_focused_text(widgets: &AiPanelModelWidgets, archived: bool) {
    if editable_has_focus(&widgets.title_entry) {
        if let Some(text) = editable_text_delegate(&widgets.title_entry) {
            text.emit_paste_clipboard();
        }
        return;
    }
    if editable_has_focus(&widgets.search) {
        if let Some(text) = editable_text_delegate(&widgets.search) {
            text.emit_paste_clipboard();
        }
        return;
    }
    if widgets.composer.has_focus() && !archived {
        widgets.composer.emit_paste_clipboard();
    }
}

impl AiPanelModel {
    fn set_redact_secrets(&mut self, enabled: bool) {
        self.redact_secrets = enabled;
        // Requests already started own independent client clones. Change only
        // future requests, without rebuilding a client or resolving credentials.
        if let Some(client) = self.client.as_mut() {
            client.redact_secrets = enabled;
        }
    }

    fn set_stream(&mut self, enabled: bool) {
        // Existing handles already own their chosen transport. Only the next
        // start_request reads this preference; changing it must not reopen the
        // panel, replace the client, or reset a chat.
        self.stream = enabled;
    }

    fn invalidate_delete_confirmation(&mut self) {
        // Old dialogs retain the old allocation, so its identity cannot be
        // reused. This is an epoch without integer wraparound/ABA.
        self.delete_epoch = Rc::new(());
    }

    fn delete_confirmation(&self) -> DeleteConfirmation {
        DeleteConfirmation {
            chat_id: self.store.active_id(),
            epoch: self.delete_epoch.clone(),
        }
    }

    fn new_chat(&mut self) -> Result<u64, ChatStoreError> {
        let id = self.store.new_chat()?;
        self.invalidate_delete_confirmation();
        Ok(id)
    }

    fn select_chat(&mut self, id: u64) -> bool {
        self.shared.retire_navigation();
        let changed = self.store.select_chat(id);
        if changed {
            self.invalidate_delete_confirmation();
        }
        changed
    }

    fn restore_chats(&mut self, snapshot: ai::ConversationSnapshot) {
        self.shared.retire_navigation();
        self.invalidate_delete_confirmation();
        self.store = restore_chat_store(snapshot);
        self.shared.restore_legacy_sources(&self.store);
    }

    fn toggle_archive(&mut self) -> Result<(), ChatStoreError> {
        self.store.toggle_archive_active()?;
        self.shared.retire_navigation();
        self.invalidate_delete_confirmation();
        Ok(())
    }

    fn delete_confirmed(
        &mut self,
        confirmation: DeleteConfirmation,
    ) -> Result<Option<u64>, ChatStoreError> {
        if confirmation.chat_id != self.store.active_id()
            || !Rc::ptr_eq(&confirmation.epoch, &self.delete_epoch)
        {
            return Ok(None);
        }
        // Consume this confirmation even if the busy policy refuses deletion.
        self.invalidate_delete_confirmation();
        let outcome = self.store.delete_active()?;
        self.shared.retire_navigation();
        self.retry_payloads.remove(&outcome.deleted_chat_id);
        self.conversation_systems.remove(&outcome.deleted_chat_id);
        Ok(Some(outcome.deleted_chat_id))
    }

    fn start_request(
        &mut self,
        widgets: &mut AiPanelModelWidgets,
        _sender: &ComponentSender<Self>,
        payload: RequestPayload,
        clear_composer: bool,
    ) -> bool {
        self.start_request_for_chat(self.store.active_id(), widgets, payload, clear_composer)
    }

    fn start_request_for_chat(
        &mut self,
        chat_id: u64,
        widgets: &mut AiPanelModelWidgets,
        mut payload: RequestPayload,
        clear_composer: bool,
    ) -> bool {
        if payload.user_text.trim().is_empty() || self.client.is_none() {
            return false;
        }
        if self.redact_secrets {
            payload.user_text = jterm_core::redact::redact_secrets(&payload.user_text);
        }
        match self.shared.prepare_for_chat(
            &self.store,
            chat_id,
            payload.user_text.clone(),
            clear_composer,
        ) {
            Ok(request) => {
                let question = self.pending_question(chat_id, payload, clear_composer);
                self.pending_shared.insert(request, question);
                widgets
                    .status
                    .set_label("Saving the draft and preparing this conversation…");
                true
            }
            Err(error) => {
                widgets.status.set_label(&error);
                false
            }
        }
    }

    fn start_request_authorized(
        &mut self,
        widgets: &mut AiPanelModelWidgets,
        sender: &ComponentSender<Self>,
        question: PendingQuestion,
        receipt: jterm_core::agent_workspace::SubmissionReceipt,
    ) -> bool {
        let PendingQuestion {
            mut payload,
            clear_composer,
            include_recent,
            ..
        } = question;
        if payload.user_text.trim().is_empty() {
            widgets.status.set_label("Message is empty.");
            return false;
        }
        if payload.user_text.len() > MAX_LIVE_MESSAGE_BYTES {
            widgets
                .status
                .set_label("Message is too large (64 KiB limit).");
            return false;
        }
        let Some(client) = self.client.clone() else {
            widgets.status.set_label("No AI provider is configured.");
            return false;
        };
        payload.user_text = payload.user_text.trim().to_string();
        let provider = crate::review_input::safe_inline_display(&client.display_name(), 256);
        let start = match self.store.begin_turn(
            payload.user_text.clone(),
            payload.context.clone(),
            format!("Thinking… ({provider})"),
            payload.restore_pending_as_draft,
        ) {
            Ok(start) => start,
            Err(ChatStoreError::Archived) => {
                widgets
                    .status
                    .set_label("Unarchive this chat before sending.");
                return false;
            }
            Err(ChatStoreError::Busy) => return false,
            Err(ChatStoreError::EmptyMessage) => {
                widgets.status.set_label("Message is empty.");
                return false;
            }
            Err(ChatStoreError::MessageTooLarge) => {
                widgets
                    .status
                    .set_label("Message is too large (64 KiB limit).");
                return false;
            }
            Err(_) => return false,
        };
        if clear_composer {
            self.rendering = true;
            self.handoff_rendering.set(true);
            widgets.composer.buffer().set_text("");
            self.rendering = false;
            self.handoff_rendering.set(false);
            self.store.set_active_draft(String::new());
        }

        let mut request_history = start.history;
        let (new_system, api_user) = if let Some(context) = start.effective_context.as_ref() {
            ai::build_block_chat_prompt(&payload.user_text, context)
        } else {
            let recent = include_recent.then(|| self.recent_context()).flatten();
            ai::build_session_prompt(&payload.user_text, recent.as_deref())
        };
        if let Some(last) = request_history
            .iter_mut()
            .rev()
            .find(|turn| turn.role == ai::Role::User)
        {
            last.text = api_user;
        }
        let system = self
            .conversation_systems
            .entry(start.token.chat_id)
            .or_insert(new_system)
            .clone();
        let token = start.token;
        self.retry_payloads.insert(token.chat_id, payload);
        let launch = match jterm_core::agent_workspace::ApiLaunch::new(
            receipt.clone(),
            &client,
            Some(system),
            &request_history,
            self.stream,
        ) {
            Ok(launch) => launch,
            Err(error) => {
                let _ = self.store.complete_error(token, error);
                return false;
            }
        };
        self.shared.attach(token, receipt);
        self.observe_hosted(
            token,
            jterm_core::agent_workspace::ApiRequest::Start(launch),
            sender,
        );
        self.render_all(widgets, sender);
        self.publish_snapshot(widgets, sender);
        true
    }

    fn observe_hosted(
        &mut self,
        token: RequestToken,
        request: jterm_core::agent_workspace::ApiRequest,
        sender: &ComponentSender<Self>,
    ) {
        let delta_sender = sender.clone();
        let done_sender = sender.clone();
        let handle = ai::ask_hosted(
            request,
            move |text| delta_sender.input(AiPanelMsg::Delta { token, text }),
            move |result| done_sender.input(AiPanelMsg::Result { token, result }),
        );
        self.requests.insert(token, handle);
    }

    fn cancel_all(&mut self) {
        let requests = std::mem::take(&mut self.requests);
        for (token, handle) in requests {
            handle.cancel();
            let _ = self.shared.hosted_finished(token);
            let _ = self
                .store
                .cancel_request(token, "Request cancelled during restore.".into());
        }
    }

    /// Materialize the durable view of the library and hand it to the app.
    ///
    /// Retry payloads are applied to a *clone*: the live composer must not
    /// gain the question of a request that is still running, while a restart
    /// must still find it. The clone is also why the detaching variant is the
    /// right one — those chats are still marked busy, and their requests die
    /// with the process.
    pub(crate) fn workspace_rows(&self, visible: bool) -> Vec<crate::workspace_navigation::Row> {
        use crate::workspace_navigation::{Action, Row};
        let summaries = self.store.summaries();
        let mut rows = self
            .shared
            .rows
            .iter()
            .map(|row| {
                let state = self
                    .shared
                    .local_id(&row.id)
                    .and_then(|id| summaries.iter().find(|chat| chat.id == id));
                Row {
                    action: Action::SharedApi(row.id.clone()),
                    title: row.title.clone(),
                    detail: format!("{} · {}", row.provider, row.presentation().status_label),
                    searchable: row.preview.clone(),
                    active: visible && state.is_some_and(|s| s.active),
                    busy: row.runtime.is_live() || state.is_some_and(|s| s.busy),
                    attention: row.attention().is_some() || state.is_some_and(|s| s.error),
                    archived: row.archived,
                    pinned: row.pinned,
                    project: row.cwd.clone(),
                    provider: row.provider.clone(),
                    updated: row.updated_at_ms,
                    source: Some(row.clone()),
                }
            })
            .collect::<Vec<_>>();
        rows.extend(
            summaries
                .into_iter()
                .filter(|chat| {
                    !self.shared.is_shared(chat.id)
                        && (chat.active || chat.busy || chat.preview != "Empty conversation")
                })
                .map(|chat| Row {
                    action: Action::Api(chat.id),
                    title: chat.title,
                    detail: if chat.preview == "Empty conversation" {
                        "API draft".into()
                    } else {
                        "API conversation · syncing".into()
                    },
                    searchable: chat.preview,
                    active: visible && chat.active,
                    busy: chat.busy,
                    attention: chat.error,
                    archived: chat.archived,
                    pinned: false,
                    project: String::new(),
                    provider: "API".into(),
                    updated: 0,
                    source: None,
                }),
        );
        rows
    }

    fn publish_snapshot(&mut self, widgets: &AiPanelModelWidgets, sender: &ComponentSender<Self>) {
        let mut durable = self.store.clone();
        for (chat_id, payload) in &self.retry_payloads {
            durable.recover_retry_payload_detaching(
                *chat_id,
                &payload.user_text,
                payload.context.clone(),
            );
        }
        // The store compacts live history before serialising, so an oversized
        // library still produces a snapshot instead of silently saving
        // nothing from here on.
        let Ok((mut snapshot, _)) = durable.snapshot_for_persistence(self.redact_secrets) else {
            return;
        };
        if snapshot
            .compact_to_measured_limit(SESSION_SNAPSHOT_AI_BUDGET, |candidate| {
                candidate.to_json().ok().map(|encoded| encoded.len())
            })
            .is_none()
        {
            return;
        }
        // Both compactions ran on the clone. Pulling their markers back is how
        // the live library learns that what it still shows is more than what
        // was saved; the library rows say so.
        if self.store.sync_truncation_markers(&snapshot) {
            self.refresh_library(&widgets.chat_list, sender);
        }
        if let Ok(encoded) = snapshot.to_json() {
            let _ = sender.output(AiPanelOutput::SnapshotChanged(encoded));
        }
    }

    fn pending_question(
        &self,
        chat_id: u64,
        payload: RequestPayload,
        clear_composer: bool,
    ) -> PendingQuestion {
        let include_recent = may_attach_recent_context(
            self.recent_available(),
            self.include_recent.get(&chat_id).copied().unwrap_or(false),
            payload.context.is_some(),
        );
        PendingQuestion {
            chat_id,
            payload,
            clear_composer,
            include_recent,
        }
    }

    fn set_history_access(&mut self, path: Option<String>, share: bool) {
        if self.history_path != path || self.share_command_context != share {
            for question in self.pending_shared.values_mut() {
                question.include_recent = false;
            }
        }
        self.history_path = path;
        self.share_command_context = share;
    }

    fn set_recent_preference(&mut self, id: u64, enabled: bool) {
        if enabled && !self.recent_available() {
            return;
        }
        self.include_recent.insert(id, enabled);
        if !enabled {
            for question in self.pending_shared.values_mut().filter(|q| q.chat_id == id) {
                question.include_recent = false;
            }
        }
    }

    fn recent_available(&self) -> bool {
        self.share_command_context && self.history_path.is_some()
    }

    fn render_recent_access(&mut self, widgets: &AiPanelModelWidgets) {
        let available = self.recent_available();
        // Consent is the outer gate: without it the box is off, unclickable,
        // and relabelled, so the panel never shows an armed control that the
        // request path would then refuse to honour.
        let opted_in = *self
            .include_recent
            .entry(self.store.active_id())
            .or_insert(true);
        // Ignore programmatic toggles and tag real toggles with the chat
        // that owned the checkbox when GTK emitted the signal.
        self.recent_owner.set(None);
        widgets.include_recent.set_active(available && opted_in);
        self.recent_owner
            .set(available.then_some(self.store.active_id()));
        widgets.include_recent.set_sensitive(available);
        widgets.include_recent.set_label(Some(if available {
            INCLUDE_RECENT_LABEL
        } else {
            INCLUDE_RECENT_WITHHELD_LABEL
        }));
        // set_label may replace GTK's internal label; restore its portrait
        // wrapping after every consent render, not just component creation.
        if let Some(label) = widgets.include_recent.child().and_downcast::<gtk::Label>() {
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_xalign(0.0);
        }
        widgets
            .include_recent
            .set_tooltip_text(Some(if available {
                INCLUDE_RECENT_TOOLTIP
            } else if self.share_command_context {
                "Enable the command history index and configure a valid path to include recent commands."
            } else {
                INCLUDE_RECENT_WITHHELD_TOOLTIP
            }));
    }

    fn render_all(&mut self, widgets: &mut AiPanelModelWidgets, sender: &ComponentSender<Self>) {
        self.rendering = true;
        self.handoff_rendering.set(true);
        widgets.title_entry.set_text(self.store.active_title());
        widgets
            .archive_button
            .set_label(if self.store.active_archived() {
                "Unarchive"
            } else {
                "Archive"
            });
        self.render_recent_access(widgets);
        widgets
            .composer
            .buffer()
            .set_text(self.store.active_draft());
        self.rendering = false;
        self.handoff_rendering.set(false);
        self.render_transcript(widgets);
        self.render_context(widgets);
        self.render_status(widgets);
        self.refresh_library(&widgets.chat_list, sender);
    }

    /// Full rebuild: every turn plus the streamed partial. Cheap when it runs
    /// on a chat switch, ruinous when it ran per streamed fragment — see
    /// [`Self::append_stream_text`].
    fn render_transcript(&mut self, widgets: &AiPanelModelWidgets) {
        let active = self.store.active_id();
        let previous = self.scroll_owner.replace(active);
        let follows = transcript_follows_stream(&widgets.transcript);
        let position = widgets.transcript.vadjustment().map(|adjustment| {
            let bottom = (adjustment.upper() - adjustment.page_size()).max(1.0);
            (
                adjustment.value(),
                (adjustment.value() / bottom).clamp(0.0, 1.0),
            )
        });
        if previous != 0 {
            if follows {
                self.scroll_positions.remove(&previous);
            } else if let Some((value, _)) = position {
                self.scroll_positions.insert(previous, value);
            }
            if previous != active {
                if let Some((_, ratio)) = position {
                    self.shared.save_position(previous, ratio);
                }
            }
        }
        let restore = if previous == active {
            (!follows)
                .then(|| position.map(|(value, _)| (false, value)))
                .flatten()
        } else {
            self.scroll_positions
                .get(&active)
                .copied()
                .map(|value| (false, value))
                .or_else(|| {
                    self.shared
                        .read_position(active)
                        .filter(|ratio| *ratio < 0.99)
                        .map(|ratio| (true, ratio))
                })
        };
        let buffer = widgets.transcript.buffer();
        buffer.set_text(
            self.earlier_history
                .get(&self.store.active_id())
                .map(String::as_str)
                .unwrap_or(""),
        );
        for turn in self.store.active_history() {
            append_transcript(
                &widgets.transcript,
                if turn.role == ai::Role::User {
                    "You"
                } else {
                    "Assistant"
                },
                &turn.text,
            );
        }
        if !self.store.active_partial().is_empty() {
            append_transcript(
                &widgets.transcript,
                "Assistant",
                self.store.active_partial(),
            );
        }
        self.rendered_partial_bytes = self.store.active_partial().len();
        if let Some((ratio, position)) = restore {
            let view = widgets.transcript.clone();
            let owner = self.scroll_owner.clone();
            gtk::glib::idle_add_local_once(move || {
                if owner.get() != active {
                    return;
                }
                if let Some(adjustment) = view.vadjustment() {
                    let bottom = (adjustment.upper() - adjustment.page_size()).max(0.0);
                    adjustment.set_value(if ratio {
                        position * bottom
                    } else {
                        position.min(bottom)
                    });
                }
            });
        } else {
            queue_scroll_to_end(&widgets.transcript, &self.scroll_queued);
        }
    }

    /// Insert only the bytes that this fragment added.
    ///
    /// `ChatStore::push_delta` only ever pushes onto the end of the partial —
    /// when the assistant budget is full it drops the incoming bytes rather
    /// than rewriting what is already stored — so the transcript's tail stays
    /// a prefix of the partial and the new bytes can be spliced in. Rendering
    /// the whole buffer per SSE fragment made one token cost O(transcript),
    /// which is what stalls the UI thread under the software renderer.
    fn append_stream_text(&mut self, widgets: &AiPanelModelWidgets) {
        match transcript_update(
            self.rendered_partial_bytes,
            self.store.active_partial().len(),
        ) {
            TranscriptUpdate::Rebuild => self.render_transcript(widgets),
            TranscriptUpdate::Unchanged => {}
            TranscriptUpdate::Append(from) => {
                // Only follow the stream when the reader is already at the
                // bottom; forge scrolls on the same condition, so scrolling
                // back through a long reply is no longer fought by the panel.
                let follow = transcript_follows_stream(&widgets.transcript);
                let buffer = widgets.transcript.buffer();
                let mut end = buffer.end_iter();
                buffer.insert(&mut end, &self.store.active_partial()[from..]);
                self.rendered_partial_bytes = self.store.active_partial().len();
                if follow {
                    queue_scroll_to_end(&widgets.transcript, &self.scroll_queued);
                }
            }
        }
    }

    fn render_context(&self, widgets: &AiPanelModelWidgets) {
        let context = self
            .retry_payloads
            .get(&self.store.active_id())
            .and_then(|payload| payload.context.as_ref())
            .or_else(|| self.store.active_context());
        if let Some(context) = context {
            let command = crate::review_input::safe_inline_display(&context.cmd, 4 * 1024);
            widgets
                .context_label
                .set_label(&format!("Block: {command} (exit {})", context.exit_code));
            widgets.context_row.set_visible(true);
        } else {
            widgets.context_row.set_visible(false);
        }
    }

    fn render_status(&self, widgets: &AiPanelModelWidgets) {
        let busy = self.store.is_active_busy();
        let idle = format!(
            "{} · Enter for new line · Ctrl+Enter to send",
            self.client.as_ref().map_or_else(
                || "API conversation".into(),
                |client| crate::review_input::safe_inline_display(&client.display_name(), 256)
            )
        );
        let status = match self.store.active_status() {
            ChatStatus::Idle => &idle,
            ChatStatus::Thinking(text) | ChatStatus::Info(text) | ChatStatus::Error(text) => text,
        };
        widgets.status.set_label(status);
        widgets.spinner.set_visible(busy);
        if busy {
            widgets.spinner.start();
        } else {
            widgets.spinner.stop();
        }
        widgets.stop_button.set_visible(busy);
        widgets.send_button.set_visible(!busy);
        widgets
            .send_button
            .set_sensitive(!self.store.active_archived());
        widgets
            .retry_button
            .set_visible(!busy && self.retry_payloads.contains_key(&self.store.active_id()));
    }

    fn refresh_library(&self, list: &gtk::ListBox, sender: &ComponentSender<Self>) {
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        for summary in self.store.summaries_filtered(&self.search) {
            let row = gtk::Button::new();
            row.add_css_class("flat");
            let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let title = gtk::Label::new(Some(&summary.title));
            title.set_halign(gtk::Align::Start);
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            if summary.active {
                title.add_css_class("heading");
            }
            let mut meta = summary.preview;
            if summary.archived {
                meta.push_str(" · Archived");
            }
            if summary.busy {
                meta.push_str(" · Thinking…");
            } else if summary.error {
                meta.push_str(" · Error");
            } else if summary.unread {
                meta.push_str(" · New reply");
            } else if summary.history_truncated {
                meta.push_str(" · Older messages trimmed");
            }
            let preview = gtk::Label::new(Some(&meta));
            preview.set_halign(gtk::Align::Start);
            preview.set_ellipsize(gtk::pango::EllipsizeMode::End);
            preview.add_css_class("dim-label");
            body.append(&title);
            body.append(&preview);
            row.set_child(Some(&body));
            let id = summary.id;
            let sender = sender.clone();
            row.connect_clicked(move |_| sender.input(AiPanelMsg::SelectChat(id)));
            list.append(&row);
        }
    }

    fn recent_context(&self) -> Option<String> {
        // Second, authoritative check. The checkbox is UI state and can be
        // stale; this is the only place the history file is opened, so the
        // consent flag is re-read here rather than trusted from the caller.
        if !self.share_command_context {
            return None;
        }
        let path = self.history_path.as_deref()?;
        let items = palette::read_history(std::path::Path::new(path), 5);
        if items.is_empty() {
            return None;
        }
        Some(
            items
                .iter()
                .rev()
                .map(|item| format!("$ {} (exit {})", item.command, item.exit_code))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

/// How one streamed fragment reaches the transcript buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TranscriptUpdate {
    /// The buffer does not yet hold the streaming row, or holds more than the
    /// store does (a chat switch, a rollback): redraw from the store.
    Rebuild,
    /// The store gained nothing renderable — the assistant byte budget is
    /// full, so `push_delta` dropped the fragment.
    Unchanged,
    /// Insert `partial[from..]` at the end of the buffer.
    Append(usize),
}

fn transcript_update(rendered: usize, partial_len: usize) -> TranscriptUpdate {
    if rendered == 0 || partial_len < rendered {
        // `rendered == 0` also covers the first fragment of a reply, which is
        // what creates the "Assistant" speaker row in the first place.
        return TranscriptUpdate::Rebuild;
    }
    if partial_len == rendered {
        return TranscriptUpdate::Unchanged;
    }
    TranscriptUpdate::Append(rendered)
}

/// Whether recent shell history may ride along with this question.
///
/// Three independent conditions, and consent is the outer one: the checkbox is
/// the per-chat opt-out *inside* the consent, and a selected Block already
/// carries its own evidence envelope so the recent lines would be noise.
fn may_attach_recent_context(
    share_command_context: bool,
    checkbox_active: bool,
    has_block_context: bool,
) -> bool {
    share_command_context && checkbox_active && !has_block_context
}

fn text_view_text(view: &gtk::TextView) -> String {
    let buffer = view.buffer();
    let (start, end) = buffer.bounds();
    buffer.text(&start, &end, true).to_string()
}

fn draft_without_retry_message(retry: &str, draft: &str) -> String {
    if draft == retry {
        return String::new();
    }
    draft
        .strip_prefix(retry)
        .and_then(|rest| rest.strip_prefix("\n\n"))
        .map_or_else(|| draft.to_string(), str::to_string)
}

fn append_transcript(view: &gtk::TextView, label: &str, body: &str) {
    let buffer = view.buffer();
    let mut end = buffer.end_iter();
    if buffer.char_count() > 0 {
        buffer.insert(&mut end, "\n\n");
    }
    buffer.insert(&mut end, label);
    buffer.insert(&mut end, "\n");
    buffer.insert(&mut end, body);
}

/// Scroll after the pending insert has been laid out, at most once per idle
/// turn. A streamed reply asks for this on every fragment and every one of
/// them ends at the same iterator, so the extra callbacks were pure cost.
fn queue_scroll_to_end(view: &gtk::TextView, queued: &Rc<Cell<bool>>) {
    if queued.replace(true) {
        return;
    }
    let view = view.clone();
    let queued = Rc::clone(queued);
    gtk::glib::idle_add_local_once(move || {
        queued.set(false);
        let mut end = view.buffer().end_iter();
        view.scroll_to_iter(&mut end, 0.0, false, 0.0, 1.0);
    });
}

/// Whether the transcript is parked at its end, i.e. the reader is following
/// the stream rather than scrolled back into it.
fn transcript_follows_stream(view: &gtk::TextView) -> bool {
    let Some(adjustment) = view.vadjustment() else {
        return true;
    };
    let bottom = adjustment.upper() - adjustment.page_size();
    adjustment.value() >= bottom - STREAM_FOLLOW_SLACK_PX
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A panel model with no widgets. Every field the tests below touch is
    /// plain data; the GTK half is exercised by hand (see handoff.md).
    fn panel_model(history_path: Option<String>, share_command_context: bool) -> AiPanelModel {
        AiPanelModel {
            history_path,
            client: None,
            stream: true,
            redact_secrets: false,
            share_command_context,
            store: new_chat_store(),
            shared: crate::workspace_chats::SharedChats::new(format!(
                "anvil:{}",
                crate::session::state_file_path()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|_| format!("window-{}", std::process::id()))
            )),
            pending_shared: HashMap::new(),
            pending_new_context: HashMap::new(),
            pending_new_drafts: HashMap::new(),
            handoff_input_epoch: Rc::new(Cell::new(0)),
            handoff_rendering: Rc::new(Cell::new(false)),
            navigation_focus: None,
            earlier_history: HashMap::new(),
            scroll_owner: Rc::new(Cell::new(0)),
            scroll_positions: HashMap::new(),
            requests: HashMap::new(),
            retry_payloads: HashMap::new(),
            conversation_systems: HashMap::new(),
            include_recent: HashMap::new(),
            recent_owner: Rc::new(Cell::new(None)),
            search: String::new(),
            draft_generation: 0,
            delete_epoch: Rc::new(()),
            rendering: false,
            rendered_partial_bytes: 0,
            scroll_queued: Rc::new(Cell::new(false)),
        }
    }

    #[test]
    fn delete_confirmation_cannot_follow_a_changed_selection() {
        let mut model = panel_model(None, false);
        let first = model.store.active_id();
        let confirmation = model.delete_confirmation();
        let second = model.new_chat().unwrap();
        assert_eq!(model.delete_confirmed(confirmation.clone()), Ok(None));
        assert_eq!(model.store.active_id(), second);
        assert!(model.select_chat(first));
        assert_eq!(model.delete_confirmed(confirmation), Ok(None));
        assert_eq!(model.store.active_id(), first);
        let confirmation = model.delete_confirmation();
        assert!(model.select_chat(second));
        assert_eq!(model.delete_confirmed(confirmation.clone()), Ok(None));
        assert!(model.select_chat(first));
        assert_eq!(model.delete_confirmed(confirmation), Ok(None));
        assert_eq!(model.store.active_id(), first);
    }

    #[test]
    fn delete_confirmation_cannot_survive_same_id_restore() {
        let mut model = panel_model(None, false);
        let confirmation = model.delete_confirmation();
        let id = model.store.active_id();
        let (snapshot, _) = model.store.snapshot_for_persistence(false).unwrap();
        model.restore_chats(snapshot);
        assert_eq!(model.store.active_id(), id);
        assert_eq!(model.delete_confirmed(confirmation), Ok(None));
        assert_eq!(model.store.active_id(), id);
    }

    #[test]
    fn delete_confirmation_cannot_survive_archive_reselection() {
        let mut model = panel_model(None, false);
        let id = model.store.active_id();
        let confirmation = model.delete_confirmation();
        model.toggle_archive().unwrap();
        assert!(model.select_chat(id));
        assert_eq!(model.delete_confirmed(confirmation), Ok(None));
        assert_eq!(model.store.active_id(), id);
    }

    #[test]
    fn delete_confirmation_deletes_only_once_without_retargeting() {
        let mut model = panel_model(None, false);
        let id = model.store.active_id();
        let confirmation = model.delete_confirmation();
        assert!(!model.select_chat(id));
        assert_eq!(model.delete_confirmed(confirmation.clone()), Ok(Some(id)));
        let replacement = model.store.active_id();
        assert_ne!(replacement, id);
        assert_eq!(model.delete_confirmed(confirmation), Ok(None));
        assert_eq!(model.store.active_id(), replacement);
        assert!(!model.select_chat(id));
    }

    #[test]
    fn redaction_setting_updates_future_client_but_not_an_existing_clone() {
        let mut model = panel_model(None, false);
        model.client = Some(
            ai::AiClient::new(
                jterm_core::ai::Provider::Ollama,
                None,
                "synthetic-model",
                "http://127.0.0.1:11434",
                128,
                None,
                false,
            )
            .unwrap(),
        );
        let started_client = model.client.clone().unwrap();
        model.set_redact_secrets(true);
        assert!(model.redact_secrets);
        assert!(model.client.as_ref().unwrap().redact_secrets);
        assert!(!started_client.redact_secrets);
        model.set_redact_secrets(false);
        assert!(!model.redact_secrets);
        assert!(!model.client.as_ref().unwrap().redact_secrets);
    }

    #[test]
    fn redaction_setting_updates_synthetic_snapshots_without_a_client() {
        // Public AWS documentation's example identifier, never a real key.
        let synthetic = "AKIAIOSFODNN7EXAMPLE";
        let mut model = panel_model(None, false);
        model.store.set_active_draft(synthetic.into());
        let id = model.store.active_id();
        let snapshot = |model: &AiPanelModel| {
            model
                .store
                .clone()
                .snapshot_for_persistence(model.redact_secrets)
                .unwrap()
                .0
                .to_json()
                .unwrap()
        };
        assert!(snapshot(&model).contains(synthetic));
        model.set_redact_secrets(true);
        assert!(model.client.is_none());
        assert!(!snapshot(&model).contains(synthetic));
        assert_eq!(model.store.active_id(), id);
        assert_eq!(model.store.active_draft(), synthetic);
        model.set_redact_secrets(false);
        assert!(snapshot(&model).contains(synthetic));
    }

    #[test]
    fn stream_setting_changes_future_requests_without_resetting_chat_state() {
        let mut model = panel_model(None, false);
        let id = model.store.new_chat().unwrap();
        model.store.set_active_draft("unsent question".into());
        model.search = "saved search".into();
        let (before, _) = model.store.snapshot_for_persistence(false).unwrap();
        let before = before.to_json().unwrap();
        for enabled in [false, true, true, false] {
            model.set_stream(enabled);
            assert_eq!(model.stream, enabled);
            assert_eq!(model.store.active_id(), id);
            assert_eq!(model.store.active_draft(), "unsent question");
            assert_eq!(model.search, "saved search");
            let (after, _) = model.store.snapshot_for_persistence(false).unwrap();
            assert_eq!(after.to_json().unwrap(), before);
        }
    }

    /// The consent flag is the outer gate on every path that could put shell
    /// history into a provider prompt. The checkbox alone must never be able
    /// to open it, which is exactly the regression this asserts.
    #[test]
    fn recent_shell_context_needs_the_sharing_consent_not_just_the_checkbox() {
        for checkbox in [false, true] {
            assert!(
                !may_attach_recent_context(false, checkbox, false),
                "consent off must withhold context (checkbox {checkbox})"
            );
        }
        assert!(may_attach_recent_context(true, true, false));
        assert!(!may_attach_recent_context(true, false, false));
        // A Block context replaces the recent lines rather than joining them.
        assert!(!may_attach_recent_context(true, true, true));
    }

    #[test]
    fn pending_questions_can_only_lose_recent_context_before_authorization() {
        let mut panel = panel_model(Some("/a".into()), true);
        let ask = |panel: &AiPanelModel, id| {
            panel.pending_question(
                id,
                RequestPayload {
                    user_text: "why did it fail?".into(),
                    context: None,
                    restore_pending_as_draft: true,
                },
                true,
            )
        };
        panel.set_recent_preference(4, false);
        panel.set_recent_preference(7, true);
        panel.pending_shared.insert(1, ask(&panel, 4));
        panel.pending_shared.insert(2, ask(&panel, 7));
        panel.set_recent_preference(4, true);
        // Another chat's checkbox, or re-rendering the same access policy,
        // cannot grant access to a question submitted with the box off.
        panel.set_history_access(Some("/a".into()), true);
        assert!(!panel.pending_shared[&1].include_recent);
        assert!(panel.pending_shared[&2].include_recent);
        panel.set_recent_preference(7, false);
        panel.set_recent_preference(7, true);
        assert!(!panel.pending_shared[&2].include_recent);
        for (path, share) in [
            (Some("/b"), true),
            (None, true),
            (Some("/a"), false),
            (Some("/b"), false),
        ] {
            panel.pending_shared.insert(3, ask(&panel, 7));
            assert!(panel.pending_shared[&3].include_recent);
            panel.set_history_access(path.map(str::to_owned), share);
            let available = share && path.is_some();
            assert_eq!(panel.recent_available(), available);
            panel.pending_shared.insert(4, ask(&panel, 7));
            assert_eq!(panel.pending_shared[&4].include_recent, available);
            panel.set_history_access(Some("/a".into()), true);
            assert!(panel.pending_shared.values().all(|q| !q.include_recent));
        }
    }

    /// The file itself must not be opened without consent. Reading it and
    /// then discarding the text would still be a local read of terminal
    /// evidence, and the checkbox default (on) makes that the common path.
    #[cfg(unix)]
    #[test]
    fn recent_context_reads_no_history_file_until_sharing_is_consented() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "anvil-ai-consent-{}-{}",
            std::process::id(),
            relm4::gtk::glib::uuid_string_random()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("history.jsonl");
        std::fs::write(
            &path,
            "{\"command\":\"ssh deploy@internal.example\",\"exit_code\":0}\n",
        )
        .unwrap();
        // `palette::read_history` refuses group/other-writable files.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let encoded = path.to_string_lossy().into_owned();

        let withheld = panel_model(Some(encoded.clone()), false);
        assert_eq!(withheld.recent_context(), None);

        let mut consented = panel_model(Some(encoded), true);
        let shared = consented
            .recent_context()
            .expect("the same file is readable once consent is granted");
        assert!(shared.contains("ssh deploy@internal.example"), "{shared}");
        assert!(consented.recent_available());
        consented.set_history_access(None, true);
        assert!(!consented.recent_available());
        assert_eq!(consented.recent_context(), None);
        assert!(
            path.exists(),
            "disabling history must not erase the user's file"
        );

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The withheld state must be visible, not silent: an unchanged label with
    /// a dead checkbox reads as a bug, and ember/frost both say why.
    #[test]
    fn the_withheld_state_names_the_config_key_that_unlocks_it() {
        assert_ne!(INCLUDE_RECENT_LABEL, INCLUDE_RECENT_WITHHELD_LABEL);
        assert!(INCLUDE_RECENT_WITHHELD_LABEL.contains("off"));
        assert!(INCLUDE_RECENT_WITHHELD_TOOLTIP.contains("ai_share_command_context"));
    }

    /// Streaming must cost the fragment, not the transcript.
    #[test]
    fn streaming_splices_the_fragment_and_rebuilds_only_when_it_must() {
        // First fragment of a reply: the "Assistant" row does not exist yet.
        assert_eq!(transcript_update(0, 12), TranscriptUpdate::Rebuild);
        // Steady state: only the new bytes.
        assert_eq!(transcript_update(12, 30), TranscriptUpdate::Append(12));
        // The assistant byte budget is full, so `push_delta` stored nothing.
        assert_eq!(transcript_update(30, 30), TranscriptUpdate::Unchanged);
        // The store shrank under us (chat switch, rollback): never splice at a
        // stale offset, redraw from the authoritative history.
        assert_eq!(transcript_update(30, 4), TranscriptUpdate::Rebuild);
    }

    /// A long reply asks to scroll on every fragment; they all end up at the
    /// same iterator, so only one idle callback may be outstanding.
    #[test]
    fn repeated_scroll_requests_collapse_into_one_pending_idle() {
        let queued = Rc::new(Cell::new(false));
        assert!(!queued.replace(true), "the first request schedules");
        assert!(
            queued.replace(true),
            "a second request while pending does not"
        );
        queued.set(false);
        assert!(!queued.replace(true), "the next idle turn schedules again");
    }

    #[test]
    fn ai_panel_icon_buttons_have_distinct_accessible_labels() {
        let labels = [
            NEW_CHAT_LABEL,
            CLOSE_AI_PANEL_LABEL,
            CLEAR_BLOCK_CONTEXT_LABEL,
            BACK_TO_CONVERSATION_LABEL,
        ];
        assert!(labels.iter().all(|label| !label.is_empty()));
        for (index, label) in labels.iter().enumerate() {
            assert!(!labels[..index].contains(label), "duplicate label: {label}");
        }
    }

    #[test]
    fn session_embedding_budget_is_below_the_outer_snapshot_limit() {
        const { assert!(SESSION_SNAPSHOT_AI_BUDGET < 4 * 1024 * 1024) }
    }

    #[test]
    fn request_token_can_key_parallel_request_maps() {
        let one = RequestToken {
            chat_id: 1,
            epoch: 2,
        };
        let two = RequestToken {
            chat_id: 2,
            epoch: 2,
        };
        let mut payloads = HashMap::new();
        payloads.insert(one, "one");
        payloads.insert(two, "two");
        assert_eq!(payloads[&one], "one");
        assert_eq!(payloads[&two], "two");
    }

    #[test]
    fn retry_removes_only_the_recovered_prefix_from_the_draft() {
        assert_eq!(draft_without_retry_message("failed", "failed"), "");
        assert_eq!(
            draft_without_retry_message("failed", "failed\n\nfollow-up"),
            "follow-up"
        );
        assert_eq!(
            draft_without_retry_message("failed", "edited failed"),
            "edited failed"
        );
    }

    #[test]
    fn composer_enter_semantics_match_chat_conventions() {
        use gtk::gdk::{Key, ModifierType};

        let cases = [
            (
                Key::Return,
                ModifierType::empty(),
                ComposerKeyAction::Newline,
            ),
            (
                Key::Return,
                ModifierType::CONTROL_MASK,
                ComposerKeyAction::Send,
            ),
            (
                Key::KP_Enter,
                ModifierType::CONTROL_MASK | ModifierType::LOCK_MASK,
                ComposerKeyAction::Send,
            ),
            (
                Key::Return,
                ModifierType::SHIFT_MASK,
                ComposerKeyAction::Newline,
            ),
            (
                Key::KP_Enter,
                ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK,
                ComposerKeyAction::Newline,
            ),
            (
                Key::Return,
                ModifierType::ALT_MASK,
                ComposerKeyAction::Proceed,
            ),
            (Key::a, ModifierType::empty(), ComposerKeyAction::Proceed),
        ];

        for (key, state, expected) in cases {
            assert_eq!(classify_composer_key(key, state), expected);
        }
    }
    #[test]
    #[ignore = "requires an isolated workspace state and native GTK display"]
    fn workspace_v2_api_composer_keeps_portrait_width_after_render() {
        gtk::init().expect("GTK display");
        crate::workspace_shell::install_css();
        let panel = AiPanelModel::builder()
            .launch(AiPanelInit {
                redact_secrets: false,
            })
            .detach();
        let find = crate::search::SearchModel::builder().launch(()).detach();
        let window = gtk::Window::new();
        window.set_decorated(false);
        window.set_default_size(360, 640);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(find.widget());
        let workspace = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        workspace.add_css_class("workspace-center");
        workspace.set_vexpand(true);
        let rail = gtk::Box::new(gtk::Orientation::Vertical, 0);
        rail.set_width_request(55);
        workspace.append(&rail);
        workspace.append(panel.widget());
        root.append(&workspace);
        window.set_child(Some(&root));
        window.present();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
        while std::time::Instant::now() < deadline {
            while gtk::glib::MainContext::default().iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            !find.widget().is_visible(),
            "closed Find constrained the workspace"
        );
        let minimum = panel.widget().measure(gtk::Orientation::Horizontal, -1).0;
        assert!(
            minimum <= 305,
            "the rendered API panel needs {minimum}px beside a 55px rail"
        );
        assert_eq!(
            window.width(),
            360,
            "API controls clamped a portrait window"
        );
        assert!(
            panel.widget().width() <= 305,
            "API controls overflowed the portrait canvas"
        );
        window.close();
    }
    #[test]
    fn workspace_handoff_receipt_preserves_later_navigation_and_typing() {
        let draft = PendingHandoffDraft {
            body: "reviewed handoff".into(),
            source_chat: 7,
            source_draft: "local draft".into(),
            source_input_epoch: 3,
        };
        assert!(draft.may_activate(7, "local draft", 3, true, true));
        assert!(!draft.may_activate(8, "local draft", 3, true, true));
        assert!(!draft.may_activate(7, "new typing", 3, true, true));
        assert!(!draft.may_activate(7, "local draft", 3, false, true));
        assert!(!draft.may_activate(7, "local draft", 3, true, false));
        assert!(
            !draft.may_activate(7, "local draft", 4, true, true),
            "IME/caret activity must retire pending input ownership"
        );
        assert_eq!(draft.body, "reviewed handoff");
    }
}
