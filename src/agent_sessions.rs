//! Native session switcher for provider-owned CLI conversations.
use crate::workspace_scope::{project_choices, ConversationScope};
use gtk::prelude::*;
use jterm_core::agent_sessions::{
    validate_session_details, AgentSession, SessionArchiveFilter, SessionCatalog, SessionLaunch,
    SessionLibraryFilter, SessionLibrarySnapshot, SessionLibraryStore, SessionPreflight,
    SessionPreflightState, SessionProvider, SessionQuery, SessionScanner, SessionSearchIndex,
    SessionSort, SessionStatus, SESSION_ALIAS_MAX_BYTES, SESSION_RESUME_ANYWAY_DELAY,
    SESSION_TAG_LIMIT, SESSION_TAG_MAX_BYTES,
};
use relm4::gtk;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "session_bulk.rs"]
mod session_bulk;

thread_local! {
    #[cfg(test)]
    static TEST_MANAGER: RefCell<std::rc::Weak<Manager>> = const { RefCell::new(std::rc::Weak::new()) };
    static MANAGER_WINDOW: RefCell<gtk::glib::WeakRef<gtk::Window>> = RefCell::new(gtk::glib::WeakRef::new());
}

pub(crate) type SessionIdentity = (SessionProvider, String);
pub(crate) type RuntimeIdentity = jterm_core::agent_workspace::ConversationId;

#[derive(Clone, Debug)]
pub(crate) struct ResumeRequest {
    pub runtime_key: RuntimeIdentity,
    pub provider: SessionProvider,
    pub id: String,
    pub title: String,
    /// None requests a verified same-window tab switch.
    pub launch: Option<SessionLaunch>,
    pub completion: Sender<Result<(), String>>,
}

/// Persistent, native workspace navigation. The same model owns scanning,
/// selection, preflight and launch receipts in both presentations.
#[derive(Clone)]
pub(crate) struct Sidebar {
    pub root: gtk::Box,
    pub supplemental: gtk::Box,
    manager: Rc<Manager>,
}

impl Sidebar {
    pub(crate) fn desktop_session(&self, id: &RuntimeIdentity) -> Option<AgentSession> {
        self.manager
            .catalog
            .borrow()
            .sessions
            .iter()
            .find(|session| runtime_identity(session) == *id)
            .cloned()
    }

    pub fn bind_navigation(&self, navigation: &super::workspace_navigation::Navigation) {
        *self.manager.navigation.borrow_mut() = Some(navigation.clone());
    }

    pub fn cli_rows(&self) -> Vec<super::workspace_navigation::Row> {
        use super::workspace_navigation::{Action, Row};
        let (deleted, replies) = {
            let catalog = self.manager.catalog.borrow();
            let library = self.manager.library.borrow();
            let mut shared = self.manager.shared.borrow_mut();
            let replies = if library.is_loaded() {
                shared.poll(&catalog, library.snapshot())
            } else {
                Vec::new()
            };
            (shared.take_deleted_updates(), replies)
        };
        for (request, result) in replies {
            self.manager.finish_workspace_save(request, result);
        }
        if !deleted.is_empty() {
            let catalog = self.manager.catalog.borrow().clone();
            self.manager.accept_catalog(catalog);
            self.manager.scanner.borrow_mut().refresh();
            if let Some(navigation) = self.manager.navigation.borrow().as_ref() {
                for id in deleted {
                    navigation.retire_conversation(&id);
                }
            }
            self.manager
                .notice
                .set_text("Session deleted from Agent Workspace.");
        }
        let catalog = self.manager.catalog.borrow();
        let shared = self.manager.shared.borrow();
        if let Some(error) = shared.error.as_ref() {
            self.manager.notice.set_text(error);
        }
        let selected = self.manager.selected.borrow();
        let live = live_session_keys(&catalog);
        catalog
            .sessions
            .iter()
            .filter_map(|session| {
                let id = shared.id(session)?;
                let row = shared.rows.get(id);
                let busy = row.is_some_and(|r| r.runtime.is_live())
                    || live.contains(&(session.provider, session.id.as_str()));
                Some(Row {
                    active: selected.as_deref() == Some(id.0.as_str()),
                    action: Action::Cli(id.clone()),
                    title: row.map_or_else(|| session.title.clone(), |r| r.title.clone()),
                    detail: format!(
                        "{} · {}",
                        session.provider.label(),
                        row.map(|r| r.presentation().status_label)
                            .unwrap_or_else(|| if busy {
                                "Observed CLI process".into()
                            } else {
                                "CLI history".into()
                            })
                    ),
                    searchable: format!(
                        "{} {}",
                        session.preview,
                        row.map(|r| r.tags.join(" ")).unwrap_or_default()
                    ),
                    busy,
                    attention: row.is_some_and(|r| r.attention().is_some()),
                    archived: row.map_or(session.archived, |r| r.archived),
                    pinned: row.is_some_and(|r| r.pinned),
                    project: session.cwd.to_string_lossy().into_owned(),
                    provider: session.provider.label().into(),
                    updated: row.map_or(session.updated_at_ms, |r| {
                        r.updated_at_ms.max(session.updated_at_ms)
                    }),
                    source: row.cloned(),
                })
            })
            .collect()
    }

    pub fn activate(&self, id: &RuntimeIdentity) {
        let position = {
            let catalog = self.manager.catalog.borrow();
            let shared = self.manager.shared.borrow();
            self.manager
                .matched
                .borrow()
                .iter()
                .position(|index| shared.id(&catalog.sessions[*index]) == Some(id))
        };
        if let Some(position) = position {
            let current = {
                let catalog = self.manager.catalog.borrow();
                let matched = self.manager.matched.borrow();
                runtime_identity(&catalog.sessions[matched[position]])
            };
            if current != *id {
                self.manager
                    .notice
                    .set_text("This session source changed. Refresh before opening it.");
                self.manager.refresh();
                return;
            }
            self.manager.page.set(position / PAGE_SIZE);
            self.manager.render();
            self.manager.list.select_row(
                self.manager
                    .list
                    .row_at_index((position % PAGE_SIZE) as i32)
                    .as_ref(),
            );
            self.manager.resume_selected();
        } else {
            self.manager
                .notice
                .set_text("This conversation changed during refresh. Search for it again.");
        }
    }

    pub fn contains(&self, id: &RuntimeIdentity) -> bool {
        let catalog = self.manager.catalog.borrow();
        let shared = self.manager.shared.borrow();
        catalog
            .sessions
            .iter()
            .any(|session| shared.id(session) == Some(id))
    }

    pub fn cli_deletion_target(&self, id: &RuntimeIdentity) -> Result<AgentSession, String> {
        let catalog = self.manager.catalog.borrow();
        let shared = self.manager.shared.borrow();
        let session = catalog
            .sessions
            .iter()
            .find(|session| shared.id(session) == Some(id))
            .ok_or("This session source changed. Refresh before deleting it.")?;
        let row = shared
            .rows
            .get(id)
            .ok_or("Wait for this session to finish indexing before deleting it.")?;
        if row.runtime.is_live() || !catalog.live_pids(session).is_empty() {
            return Err("Stop the running CLI session before deleting it.".into());
        }
        let mut target = session.clone();
        target.title.clone_from(&row.title);
        Ok(target)
    }

    pub fn delete_cli_session(&self, id: &RuntimeIdentity) -> Result<(), String> {
        let session = self.cli_deletion_target(id)?;
        self.manager
            .shared
            .borrow_mut()
            .delete(id.clone(), session)?;
        self.manager.notice.set_text("Deleting session…");
        Ok(())
    }

    pub fn organize(&self, id: &RuntimeIdentity, pinned: Option<bool>, archived: Option<bool>) {
        let mut change = jterm_core::agent_workspace::WorkspaceOrganization::new(id.clone());
        change.pinned = pinned;
        change.archived = archived;
        if let Err(error) = self.manager.shared.borrow_mut().organize(vec![change]) {
            self.manager.notice.set_text(&error);
        }
    }

    pub fn shared_row(
        &self,
        id: &RuntimeIdentity,
    ) -> Option<jterm_core::agent_workspace::WorkspaceRow> {
        self.manager.shared.borrow().rows.get(id).cloned()
    }

    pub fn task_id(&self, namespace: &str, native_id: &str) -> Option<RuntimeIdentity> {
        self.manager
            .shared
            .borrow_mut()
            .task_id(namespace, native_id)
    }

    pub fn index_tasks(&self, rows: Vec<jterm_core::agent_workspace::WorkspaceRow>) {
        self.manager.shared.borrow_mut().index_tasks(rows);
    }

    pub fn external_tasks(
        &self,
        owned: &HashSet<RuntimeIdentity>,
    ) -> Vec<super::workspace_navigation::Row> {
        use super::workspace_navigation::{Action, Row};
        let mut shared = self.manager.shared.borrow_mut();
        shared.retain_owned_tasks(owned);
        shared
            .rows
            .values()
            .filter(|row| {
                row.kind == jterm_core::agent_workspace::ConversationKind::Task
                    && !owned.contains(&row.id)
            })
            .map(|row| Row {
                action: Action::ExternalTask(row.id.clone()),
                title: row.title.clone(),
                detail: format!("{} · {}", row.provider, row.presentation().status_label),
                searchable: format!("{} {}", row.preview, row.tags.join(" ")),
                active: false,
                busy: row.runtime.is_live(),
                attention: row.attention().is_some(),
                archived: row.archived,
                pinned: row.pinned,
                project: row.cwd.clone(),
                provider: row.provider.clone(),
                updated: row.updated_at_ms,
                source: Some(row.clone()),
            })
            .collect()
    }

    pub fn set_terminal_active(&self, active: bool) {
        self.manager.terminal_active.set(active);
        let selected = self.manager.list.selected_row().is_some();
        self.manager.readiness.set_visible(active && selected);
        self.manager.resume.set_visible(active && selected);
    }

    pub fn show_codex_sessions(&self) {
        // Opening from the palette repeatedly should never switch the scope off.
        self.manager.codex_scope.set_active(true);
    }

    pub fn focus_search(&self) {
        self.manager.search.grab_focus();
        self.manager.search.select_region(0, -1);
    }

    pub fn set_existing(&self, existing: HashSet<RuntimeIdentity>) {
        if *self.manager.existing.borrow() != existing {
            *self.manager.existing.borrow_mut() = existing;
            self.manager.refresh_selection();
        }
    }

    pub fn set_projects(&self, projects: Vec<PathBuf>) {
        let projects = project_choices(projects);
        if *self.manager.supplemental_projects.borrow() != projects {
            *self.manager.supplemental_projects.borrow_mut() = projects;
            self.manager.render_view(true);
        }
    }

    pub fn filter(&self) -> super::workspace_navigation::Filter {
        super::workspace_navigation::Filter {
            query: self.manager.search.text().to_string(),
            kind: ConversationScope::ALL
                .get(self.manager.kind_scope.selected() as usize)
                .copied()
                .unwrap_or_default(),
            provider: match self.manager.provider.selected() {
                1 => Some("Codex".into()),
                2 => Some("Claude".into()),
                _ => None,
            },
            needs_attention: self.manager.status.selected() == 2,
            running: self.manager.live_only.is_active() || self.manager.status.selected() == 1,
            pinned: self.manager.saved_view.selected() == 1,
            archive: self.manager.archive_view.selected(),
            project: if self.manager.project_only.is_active() {
                self.manager.current_directory.clone()
            } else {
                self.manager.selected_project.borrow().clone()
            },
        }
    }

    pub fn connect_query_changed(&self, callback: impl Fn(String) + 'static) {
        self.manager
            .search
            .connect_changed(move |search| callback(search.text().to_string()));
    }
}

pub(crate) fn sidebar(
    parent: &impl IsA<gtk::Window>,
    current_directory: Option<PathBuf>,
    library: Rc<RefCell<SessionLibraryStore>>,
    existing: HashSet<RuntimeIdentity>,
    launch: impl Fn(ResumeRequest) + 'static,
) -> Sidebar {
    build(
        parent,
        current_directory,
        library,
        existing,
        launch,
        true,
        true,
    )
}

struct Activation {
    key: RuntimeIdentity,
    existing: bool,
    result: Receiver<Result<(), String>>,
}

#[derive(Clone)]
struct OrganizationDraft {
    // The batch store uses provider/native ID, while the editor uses the
    // source-qualified workspace identity. Keep both instead of rebuilding
    // one namespace with a string format when admitting a batch action.
    target: SessionIdentity,
    alias: String,
    tags: String,
    error: Option<String>,
}

#[derive(PartialEq, Eq)]
struct SessionActionIdentity {
    key: String,
    pinned: bool,
    archived: bool,
    open_here: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionQuickView {
    All,
    NeedsInput,
    Live,
    Pinned,
    Archived,
}

impl SessionQuickView {
    const ALL: [Self; 5] = [
        Self::All,
        Self::NeedsInput,
        Self::Live,
        Self::Pinned,
        Self::Archived,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "Active",
            Self::NeedsInput => "Needs input",
            Self::Live => "Live CLI",
            Self::Pinned => "Pinned",
            Self::Archived => "Archived",
        }
    }
}

// Positions in ConversationScope::ALL and the provider dropdown, respectively.
const CODEX_CLI_SCOPE: (u32, u32) = (1, 1);

struct Manager {
    embedded: bool,
    terminal_active: Cell<bool>,
    shared: RefCell<super::workspace_cli::SharedCli>,
    navigation: RefCell<Option<super::workspace_navigation::Navigation>>,
    bulk: session_bulk::SessionBulk,
    window: gtk::glib::WeakRef<gtk::Window>,
    library: Rc<RefCell<SessionLibraryStore>>,
    existing: RefCell<HashSet<RuntimeIdentity>>,
    preflight: RefCell<SessionPreflight>,
    confirmation: RefCell<Option<RuntimeIdentity>>,
    activation: RefCell<Option<Activation>>,
    enter_down: Rc<Cell<bool>>,
    completed_activation: Rc<Cell<bool>>,
    saved_view: gtk::DropDown,
    archive_view: gtk::DropDown,
    kind_scope: gtk::DropDown,
    codex_scope: gtk::ToggleButton,
    previous_scope: Cell<Option<(u32, u32)>>,
    quick_views: Vec<(SessionQuickView, gtk::Button)>,
    project: gtk::DropDown,
    project_paths: RefCell<Vec<PathBuf>>,
    supplemental_projects: RefCell<Vec<PathBuf>>,
    project_labels: RefCell<Vec<String>>,
    selected_project: RefCell<Option<PathBuf>>,
    alias: gtk::Entry,
    tags: gtk::Entry,
    save_details: gtk::Button,
    revert_details: gtk::Button,
    organization_notice: gtk::Label,
    organization_key: RefCell<Option<String>>,
    organization_dirty: Cell<bool>,
    organization_drafts: RefCell<HashMap<String, OrganizationDraft>>,
    organization_saving: RefCell<Option<String>>,
    workspace_saves: RefCell<HashMap<u64, String>>,
    organization_error: RefCell<Option<String>>,
    action_identity: RefCell<Option<SessionActionIdentity>>,
    archive: gtk::Button,
    pinned_first: gtk::CheckButton,
    pin: gtk::ToggleButton,
    library_status: gtk::Label,
    readiness: gtk::Label,
    scanner: RefCell<SessionScanner>,
    catalog: RefCell<SessionCatalog>,
    visible: RefCell<Vec<AgentSession>>,
    search_index: RefCell<SessionSearchIndex>,
    rows: RefCell<Vec<SessionRow>>,
    matched: RefCell<Vec<usize>>,
    page: Cell<usize>,
    updating: Cell<bool>,
    current_directory: Option<PathBuf>,
    list_scroll: gtk::ScrolledWindow,
    project_only: gtk::CheckButton,
    sort: gtk::DropDown,
    clear: gtk::Button,
    previous_page: gtk::Button,
    next_page: gtk::Button,
    page_label: gtk::Label,
    refresh_notice: RefCell<Option<String>>,
    list: gtk::ListBox,
    search: gtk::SearchEntry,
    provider: gtk::DropDown,
    status: gtk::DropDown,
    live_only: gtk::CheckButton,
    overview: gtk::Label,
    notice: gtk::Label,
    detail: gtk::Label,
    resume: gtk::Button,
    refresh: gtk::Button,
    selected: RefCell<Option<String>>,
    /// A cheap prefilter for restoring the visible or temporarily hidden selection.
    /// Only the full source-qualified identity can confirm a match.
    selected_native: RefCell<Option<SessionIdentity>>,
    /// Identity the user had selected when a background refresh (or their
    /// own organization change) removed it from the view. Nothing else is
    /// selected in its place; it is restored if a later refresh shows it again.
    hidden_selection: RefCell<Option<String>>,
    /// The user's own latest organization change and the sentence explaining
    /// it, kept only while it explains why that identity left the view.
    own_change: RefCell<Option<(String, &'static str)>>,
    /// A live-elsewhere warning the user has seen. The next explicit Resume
    /// starts another CLI, for that one attempt only.
    conflict_ack: RefCell<Option<ConflictAck>>,
    copy_command: gtk::Button,
    /// A first Escape with unsaved name/tag drafts only warns.
    escape_armed: Cell<bool>,
    library_ui: RefCell<Option<LibraryUiState>>,
    launch: Box<dyn Fn(ResumeRequest)>,
}

/// A shown "already running elsewhere" warning.
#[derive(Clone, Debug)]
struct ConflictAck {
    key: RuntimeIdentity,
    /// The Enter press that showed the warning is still held, so key repeat
    /// cannot confirm it.
    held: bool,
    /// A repeat sooner than `SESSION_RESUME_ANYWAY_DELAY` (a double-click or
    /// a quick double Enter) is ignored, so the warning is never confirmed
    /// unread.
    armed_at: Instant,
}

const ARCHIVED_OUT_OF_VIEW: &str = "You archived this session locally, so it left this view. Choose the Archived quick view or All conversations to find or restore it.";
const RESTORED_OUT_OF_VIEW: &str = "You restored this session to the active library, so it left this view. Choose Active or All conversations to find it.";
const UNPINNED_OUT_OF_VIEW: &str =
    "You unpinned this session, so it left this view. Choose Active to find it.";
const DETAILS_OUT_OF_VIEW: &str = "Its new name or tags no longer match the search or filters, so it left this view. Clear filters to find it.";

/// Library facts that change controls; the 100 ms tick redraws only on change.
#[derive(Clone, PartialEq, Eq)]
struct LibraryUiState {
    loaded: bool,
    saving: bool,
    error: Option<String>,
    pinned: usize,
}

/// Background rescans start this long after the previous scan finished.
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

fn runtime_identity(session: &AgentSession) -> RuntimeIdentity {
    jterm_core::agent_workspace::session_id(session).unwrap_or_else(|_| {
        jterm_core::agent_workspace::ConversationId(format!(
            "{}:{}:{}",
            session.provider.label(),
            session.source.display(),
            session.id
        ))
    })
}

fn identity(session: &AgentSession) -> String {
    runtime_identity(session).0
}

fn live_session_keys(catalog: &SessionCatalog) -> HashSet<(SessionProvider, &str)> {
    catalog
        .live_processes
        .iter()
        .map(|process| (process.provider, process.id.as_str()))
        .collect()
}

fn selection_position<'a>(
    mut sessions: impl Iterator<Item = &'a AgentSession>,
    selected: Option<&str>,
    native: Option<&SessionIdentity>,
) -> Option<usize> {
    let selected = selected?;
    // Resolving an identity can read the machine ID and canonicalize a
    // provider home. Recheck every possible source, including duplicate UUIDs.
    sessions.position(|session| {
        native.is_none_or(|(provider, id)| session.provider == *provider && session.id == *id)
            && identity(session) == selected
    })
}

fn age(updated: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let seconds = now.saturating_sub(updated) / 1000;
    if seconds < 60 {
        "just now".into()
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else if seconds < 86400 {
        format!("{}h ago", seconds / 3600)
    } else {
        format!("{}d ago", seconds / 86400)
    }
}

const PAGE_SIZE: usize = 80;

struct SessionRow {
    key: String,
    row: gtk::ListBoxRow,
    checked: gtk::CheckButton,
    title: gtk::Label,
    meta: gtk::Label,
    cwd: gtk::Label,
}

fn set_label(label: &gtk::Label, value: &str) {
    if label.text().as_str() != value {
        label.set_text(value);
    }
}

impl SessionRow {
    fn new(session: &AgentSession) -> Self {
        let row = gtk::ListBoxRow::new();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 4);
        content.set_margin_top(10);
        content.set_margin_bottom(10);
        content.set_margin_start(12);
        content.set_margin_end(12);
        let title = gtk::Label::new(None);
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.add_css_class("heading");
        let meta = gtk::Label::new(None);
        meta.set_xalign(0.0);
        meta.set_ellipsize(gtk::pango::EllipsizeMode::End);
        meta.add_css_class("dim-label");
        let cwd = gtk::Label::new(None);
        cwd.set_xalign(0.0);
        cwd.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        cwd.add_css_class("dim-label");
        content.append(&title);
        content.append(&meta);
        content.append(&cwd);
        let checked = gtk::CheckButton::new();
        checked.set_valign(gtk::Align::Center);
        checked.set_tooltip_text(Some(
            "Select this session for batch changes · Space to toggle",
        ));
        checked.update_property(&[gtk::accessible::Property::Label(
            "Select session for batch changes",
        )]);
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        line.set_margin_start(8);
        content.set_hexpand(true);
        line.append(&checked);
        line.append(&content);
        row.set_child(Some(&line));
        Self {
            key: identity(session),
            row,
            checked,
            title,
            meta,
            cwd,
        }
    }

    fn update(
        &self,
        session: &AgentSession,
        catalog: &SessionCatalog,
        library: &SessionLibrarySnapshot,
    ) {
        let facts = library.facts(session.provider, &session.id);
        set_label(
            &self.title,
            &format!(
                "{}{}",
                if facts.pinned { "★ " } else { "" },
                facts.display_title(&session.title)
            ),
        );
        let pids = catalog.live_pids(session);
        let live = if pids.is_empty() {
            String::new()
        } else {
            format!(
                "  ·  CLI process observed (PID {})",
                pids.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let resumed = facts
            .last_resumed_ms
            .map(|time| format!(" · Resumed {}", age(time)))
            .unwrap_or_default();
        let tags = if facts.tags.is_empty() {
            String::new()
        } else {
            format!("  ·  #{}", facts.tags.join("  #"))
        };
        let archive = if facts.archived {
            "  ·  Locally archived"
        } else {
            ""
        };
        let meta = format!(
            "{}  ·  {}  ·  {}{live}{resumed}{tags}{archive}",
            session.provider.label(),
            session.status.label(),
            age(session.updated_at_ms)
        );
        if self.meta.text().as_str() != meta {
            self.meta.set_text(&meta);
            self.meta.set_tooltip_text(Some(&meta));
        }
        if self.cwd.get_visible() {
            let cwd = session.cwd.to_string_lossy();
            if self.cwd.text().as_str() != cwd.as_ref() {
                self.cwd.set_text(&cwd);
                self.cwd.set_tooltip_text(Some(&cwd));
            }
        }
    }
}

impl Manager {
    /// Explicit refresh (open, F5 or the Refresh button): rescan history,
    /// reload shared organization and recheck the selected launch.
    fn refresh(&self) {
        self.preflight.borrow_mut().refresh();
        self.library.borrow_mut().refresh();
        if self.scanner.borrow_mut().refresh() {
            self.refresh.set_sensitive(false);
            *self.refresh_notice.borrow_mut() = Some(self.notice.text().to_string());
            self.notice
                .set_text("Reading local Codex and Claude sessions…");
        }
    }

    /// Quiet background refresh, measured from the end of the previous scan
    /// so a slow history never causes back-to-back rescans or lock churn.
    fn refresh_in_background(&self) {
        if self
            .scanner
            .borrow_mut()
            .refresh_if_idle_for(AUTO_REFRESH_INTERVAL)
        {
            self.library.borrow_mut().refresh();
        }
    }

    fn accept_catalog(&self, mut catalog: SessionCatalog) {
        {
            let shared = self.shared.borrow();
            catalog
                .sessions
                .retain(|session| !shared.is_deleted(session));
        }
        self.refresh.set_sensitive(true);
        let changed = *self.catalog.borrow() != catalog;
        if changed {
            *self.search_index.borrow_mut() = SessionSearchIndex::new(&catalog);
            *self.catalog.borrow_mut() = catalog;
            self.render_view(true);
        } else {
            // Keep the existing rows, but a provider symlink can change
            // its target without changing any of the scanned fields.
            if let Some(notice) = self.refresh_notice.borrow_mut().take() {
                if self.notice.text().as_str() == "Reading local Codex and Claude sessions…" {
                    self.notice.set_text(&notice);
                }
            }
            self.update_rows();
            self.refresh_selection();
        }
        self.refresh_notice.borrow_mut().take();
    }

    fn filters_changed(&self) {
        if self.updating.get() {
            return;
        }
        self.page.set(0);
        self.selected.borrow_mut().take();
        self.hidden_selection.borrow_mut().take();
        self.render();
        if let Some(navigation) = self.navigation.borrow().as_ref() {
            navigation.filters_changed();
        }
    }

    fn toggle_codex_scope(&self, active: bool) {
        if self.updating.replace(true) {
            return;
        }
        // Set both controls as one change. The catalog and indexed search
        // always read the same pair, with no intermediate provider-only query.
        let (kind, provider) = if active {
            self.previous_scope
                .set(Some((self.kind_scope.selected(), self.provider.selected())));
            CODEX_CLI_SCOPE
        } else {
            self.previous_scope.take().unwrap_or_default()
        };
        self.kind_scope.set_selected(kind);
        self.provider.set_selected(provider);
        self.updating.set(false);
        self.filters_changed();
    }

    fn clear_filters(&self) {
        self.updating.set(true);
        self.search.set_text("");
        self.provider.set_selected(0);
        self.status.set_selected(0);
        self.live_only.set_active(false);
        self.project_only.set_active(false);
        self.sort.set_selected(0);
        self.saved_view.set_selected(0);
        self.archive_view.set_selected(0);
        self.kind_scope.set_selected(0);
        self.project.set_selected(0);
        self.selected_project.borrow_mut().take();
        self.pinned_first.set_active(true);
        self.updating.set(false);
        self.filters_changed();
        self.search.grab_focus();
    }

    fn set_quick_view(&self, view: SessionQuickView) {
        self.updating.set(true);
        self.status
            .set_selected(if view == SessionQuickView::NeedsInput {
                2
            } else {
                0
            });
        self.live_only.set_active(view == SessionQuickView::Live);
        if !self.embedded || matches!(view, SessionQuickView::Pinned | SessionQuickView::Archived) {
            self.saved_view
                .set_selected(if view == SessionQuickView::Pinned {
                    1
                } else {
                    0
                });
            self.archive_view
                .set_selected(if view == SessionQuickView::Archived {
                    1
                } else {
                    0
                });
        }
        self.updating.set(false);
        self.filters_changed();
    }

    fn update_projects(&self) {
        let library = self.library.borrow();
        let projects = self.search_index.borrow().projects(library.snapshot());
        let paths = {
            let supplemental = self.supplemental_projects.borrow();
            let selected = self.selected_project.borrow();
            let mut seen = HashSet::new();
            projects
                .iter()
                .map(|project| &project.root)
                .chain(supplemental.iter())
                .chain(selected.iter())
                .filter(|path| seen.insert(*path))
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut labels = vec!["All projects".to_string()];
        let project_counts = projects
            .iter()
            .map(|project| (&project.root, (project.total, project.archived)))
            .collect::<HashMap<_, _>>();
        labels.extend(paths.iter().enumerate().map(|(index, path)| {
            if self.embedded {
                return jterm_core::review_input::safe_inline_display(&path.to_string_lossy(), 160);
            }
            let counts = project_counts.get(path).copied().unwrap_or_default();
            format!(
                "{} · {}  ·  {} active · {} archived",
                index + 1,
                jterm_core::review_input::safe_inline_display(&path.to_string_lossy(), 160),
                counts.0,
                counts.1,
            )
        }));
        let selected = self
            .selected_project
            .borrow()
            .as_ref()
            .and_then(|path| paths.iter().position(|candidate| candidate == path))
            .map_or(0, |index| index as u32 + 1);
        if *self.project_paths.borrow() != paths || *self.project_labels.borrow() != labels {
            let strings = labels.iter().map(String::as_str).collect::<Vec<_>>();
            self.project
                .set_model(Some(&gtk::StringList::new(&strings)));
            *self.project_paths.borrow_mut() = paths;
            *self.project_labels.borrow_mut() = labels;
        }
        self.project.set_selected(selected);
    }

    fn render(&self) {
        self.render_view(false);
    }

    fn standalone_matches(
        &self,
        query_text: &str,
        selected_project: Option<&std::path::Path>,
    ) -> (Vec<usize>, [usize; 5]) {
        let query = SessionQuery {
            text: query_text,
            provider: match self.provider.selected() {
                1 => Some(SessionProvider::Codex),
                2 => Some(SessionProvider::Claude),
                _ => None,
            },
            status: match self.status.selected() {
                1 => Some(SessionStatus::Working),
                2 => Some(SessionStatus::Waiting),
                3 => Some(SessionStatus::Idle),
                4 => Some(SessionStatus::Unknown),
                5 => Some(SessionStatus::Archived),
                _ => None,
            },
            live_only: self.live_only.is_active(),
            project: if self.project_only.is_active() {
                self.current_directory.as_deref()
            } else {
                selected_project
            },
            sort: match self.sort.selected() {
                1 => SessionSort::Recent,
                2 => SessionSort::LiveFirst,
                3 => SessionSort::RecentlyResumed,
                _ => SessionSort::Relevance,
            },
        };
        let matches = self.search_index.borrow().query_with_library(
            &query,
            self.library.borrow().snapshot(),
            SessionLibraryFilter {
                pinned_only: self.saved_view.selected() == 1,
                recent_only: self.saved_view.selected() == 2,
                pinned_first: self.pinned_first.is_active(),
                archive: match self.archive_view.selected() {
                    1 => SessionArchiveFilter::Archived,
                    2 => SessionArchiveFilter::All,
                    _ => SessionArchiveFilter::Active,
                },
            },
        );
        let summary_matches = self.search_index.borrow().query_with_library(
            &SessionQuery {
                status: None,
                live_only: false,
                ..query
            },
            self.library.borrow().snapshot(),
            SessionLibraryFilter {
                archive: SessionArchiveFilter::All,
                ..Default::default()
            },
        );
        let catalog = self.catalog.borrow();
        let library = self.library.borrow();
        let live = live_session_keys(&catalog);
        // One library lookup per matching row feeds all five counts.
        let mut counts = [0usize; 5];
        for index in &summary_matches {
            let session = &catalog.sessions[*index];
            let facts = library.snapshot().facts(session.provider, &session.id);
            if facts.archived {
                counts[4] += 1;
                continue;
            }
            counts[0] += 1;
            counts[1] += usize::from(session.status == SessionStatus::Waiting);
            counts[2] += usize::from(live.contains(&(session.provider, session.id.as_str())));
            counts[3] += usize::from(facts.pinned);
        }
        let attention = catalog
            .sessions
            .iter()
            .filter(|session| {
                session.status == SessionStatus::Waiting
                    && !library
                        .snapshot()
                        .facts(session.provider, &session.id)
                        .archived
            })
            .count();
        set_label(
            &self.overview,
            &format!(
                "{} sessions  ·  {} match  ·  {} last needed input  ·  {} live CLI conversations",
                catalog.sessions.len(),
                matches.len(),
                attention,
                live.len()
            ),
        );
        (matches, counts)
    }

    fn render_view(&self, preserve_view: bool) {
        self.finish_organization_save();
        if self.updating.replace(true) {
            return;
        }
        // A background refresh keeps the user's chosen identity, including one
        // an earlier refresh hid; explicit filter changes start from the top.
        let selected = self.selected.borrow().clone().or_else(|| {
            preserve_view
                .then(|| self.hidden_selection.borrow().clone())
                .flatten()
        });
        let offset = self.list_scroll.vadjustment().value();
        self.update_projects();
        let query_text = self.search.text();
        let selected_project = self.selected_project.borrow();
        let catalog = self.catalog.borrow();
        // Embedded navigation applies the workspace query to CLI, API and
        // task rows together. Its hidden list only maps activations to sources.
        let (matches, counts) = if self.embedded {
            ((0..catalog.sessions.len()).collect(), [0; 5])
        } else {
            self.standalone_matches(query_text.as_str(), selected_project.as_deref())
        };
        {
            for (view, button) in &self.quick_views {
                let count = counts[match view {
                    SessionQuickView::All => 0,
                    SessionQuickView::NeedsInput => 1,
                    SessionQuickView::Live => 2,
                    SessionQuickView::Pinned => 3,
                    SessionQuickView::Archived => 4,
                }];
                if self.embedded {
                    button.set_label(match view {
                        SessionQuickView::All => "All activity",
                        SessionQuickView::NeedsInput => "Needs you",
                        SessionQuickView::Live => "Running",
                        _ => view.label(),
                    });
                } else {
                    button.set_label(&format!("{}  {count}", view.label()));
                }
                let active = match view {
                    SessionQuickView::All => {
                        self.status.selected() == 0
                            && !self.live_only.is_active()
                            && (self.embedded
                                || (self.saved_view.selected() == 0
                                    && self.archive_view.selected() == 0))
                    }
                    SessionQuickView::NeedsInput => {
                        self.status.selected() == 2
                            && !self.live_only.is_active()
                            && (self.embedded
                                || (self.saved_view.selected() == 0
                                    && self.archive_view.selected() == 0))
                    }
                    SessionQuickView::Live => {
                        self.status.selected() == 0
                            && self.live_only.is_active()
                            && (self.embedded
                                || (self.saved_view.selected() == 0
                                    && self.archive_view.selected() == 0))
                    }
                    SessionQuickView::Pinned => {
                        self.status.selected() == 0
                            && !self.live_only.is_active()
                            && self.saved_view.selected() == 1
                            && self.archive_view.selected() == 0
                    }
                    SessionQuickView::Archived => {
                        self.status.selected() == 0
                            && !self.live_only.is_active()
                            && self.saved_view.selected() == 0
                            && self.archive_view.selected() == 1
                    }
                };
                if active {
                    button.add_css_class("suggested-action");
                } else {
                    button.remove_css_class("suggested-action");
                }
            }
        }
        if preserve_view {
            if let Some(position) = selection_position(
                matches.iter().map(|index| &catalog.sessions[*index]),
                selected.as_deref(),
                self.selected_native.borrow().as_ref(),
            ) {
                self.page.set(position / PAGE_SIZE);
            }
        }
        let pages = matches.len().div_ceil(PAGE_SIZE).max(1);
        self.page.set(self.page.get().min(pages - 1));
        let start = (self.page.get() * PAGE_SIZE).min(matches.len());
        let end = (start + PAGE_SIZE).min(matches.len());
        let sessions: Vec<_> = matches[start..end]
            .iter()
            .map(|index| catalog.sessions[*index].clone())
            .collect();
        set_label(
            &self.page_label,
            &format!(
                "{}–{} of {}  ·  Page {} / {}",
                if matches.is_empty() { 0 } else { start + 1 },
                end,
                matches.len(),
                self.page.get() + 1,
                pages
            ),
        );
        self.previous_page.set_sensitive(self.page.get() > 0);
        self.next_page.set_sensitive(self.page.get() + 1 < pages);
        let can_clear = !query_text.trim().is_empty()
            || self.provider.selected() != 0
            || self.status.selected() != 0
            || self.live_only.is_active()
            || self.project_only.is_active()
            || self.sort.selected() != 0
            || self.saved_view.selected() != 0
            || self.archive_view.selected() != 0
            || selected_project.is_some()
            || self.kind_scope.selected() != 0
            || !self.pinned_first.is_active();
        self.clear.set_sensitive(can_clear);
        if self.embedded {
            self.clear.set_visible(can_clear);
            // A manual type/provider change supersedes a previous shortcut.
            let active = (self.kind_scope.selected(), self.provider.selected()) == CODEX_CLI_SCOPE;
            if !active {
                self.previous_scope.take();
            }
            self.codex_scope.set_active(active);
        }
        self.notice.set_text(if self.embedded {
            catalog.warnings.first().map(String::as_str).unwrap_or("")
        } else if catalog.sessions.is_empty() {
            "No saved sessions found. Start Codex or Claude, then refresh. Custom CODEX_HOME and CLAUDE_CONFIG_DIR are supported."
        } else if matches.is_empty() {
            "No matching sessions. Clear filters or try a project, title, session ID, branch or conversation text."
        } else if catalog.warnings.is_empty() {
            "↑ / ↓ navigate · PgUp / PgDn change page · Ctrl+Home / End jump · Ctrl+L search · Enter resume · Esc close. States describe the latest saved event."
        } else { &catalog.warnings[0] });
        if !self.embedded {
            if let Some(error) = SessionSearchIndex::query_error(query_text.as_str()) {
                self.notice.set_text(&error);
            }
        }
        drop(catalog);
        drop(selected_project);
        *self.matched.borrow_mut() = matches;
        let same_rows = {
            let rows = self.rows.borrow();
            rows.len() == sessions.len()
                && rows
                    .iter()
                    .zip(&sessions)
                    .all(|(row, session)| row.key == identity(session))
        };
        *self.visible.borrow_mut() = sessions;
        if !same_rows {
            while let Some(child) = self.list.first_child() {
                self.list.remove(&child);
            }
            let rows: Vec<_> = self
                .visible
                .borrow()
                .iter()
                .map(|session| {
                    let row = SessionRow::new(session);
                    if self.embedded {
                        row.checked.set_visible(false);
                        row.cwd.set_visible(false);
                    }
                    row
                })
                .collect();
            for (row, session) in rows.iter().zip(self.visible.borrow().iter()) {
                self.wire_batch_check(row, (session.provider, session.id.clone()));
                self.list.append(&row.row);
            }
            *self.rows.borrow_mut() = rows;
        }
        self.update_rows();
        self.sync_batch_checks();
        self.update_batch_controls();
        let visible_index = selection_position(
            self.visible.borrow().iter(),
            selected.as_deref(),
            self.selected_native.borrow().as_ref(),
        );
        let selected_index = match (visible_index, preserve_view, selected) {
            (Some(index), _, _) => {
                self.hidden_selection.borrow_mut().take();
                Some(index)
            }
            // A background refresh removed the chosen conversation. Never
            // substitute another row: a later Enter must not resume a session
            // the user did not pick.
            (None, true, Some(hidden)) => {
                *self.hidden_selection.borrow_mut() = Some(hidden);
                None
            }
            (None, _, _) => {
                self.hidden_selection.borrow_mut().take();
                (!self.embedded).then_some(0)
            }
        };
        match selected_index.and_then(|index| self.list.row_at_index(index as i32)) {
            Some(row) => self.list.select_row(Some(&row)),
            None => self.list.select_row(None::<&gtk::ListBoxRow>),
        }
        // Once the user's own change has settled, it explains a detached
        // selection only for that identity; otherwise forget it.
        if !self.library.borrow().is_saving() {
            let stale = self.own_change.borrow().as_ref().is_some_and(|(key, _)| {
                self.hidden_selection.borrow().as_deref() != Some(key.as_str())
            });
            if stale {
                self.own_change.borrow_mut().take();
            }
        }
        self.updating.set(false);
        self.show_selection(self.list.selected_row().map(|row| row.index() as usize));
        if !same_rows {
            let adjustment = self.list_scroll.vadjustment();
            let value = if preserve_view { offset } else { 0.0 };
            gtk::glib::idle_add_local_once(move || {
                adjustment
                    .set_value(value.min(
                        (adjustment.upper() - adjustment.page_size()).max(adjustment.lower()),
                    ));
            });
        }
    }

    fn update_rows(&self) {
        if self.embedded {
            // The navigation surface owns the displayed labels.
            return;
        }
        let catalog = self.catalog.borrow();
        for (row, session) in self.rows.borrow().iter().zip(self.visible.borrow().iter()) {
            row.update(session, &catalog, self.library.borrow().snapshot());
        }
    }

    fn change_page(&self, delta: isize) {
        let pages = self.matched.borrow().len().div_ceil(PAGE_SIZE).max(1);
        self.page
            .set(self.page.get().saturating_add_signed(delta).min(pages - 1));
        self.render();
    }

    fn navigate(&self, key: gtk::gdk::Key) -> bool {
        let count = self.matched.borrow().len();
        let selected = self.list.selected_row().map(|row| row.index() as usize);
        let current = self.page.get() * PAGE_SIZE + selected.unwrap_or(0);
        let next = match key {
            // With nothing selected (for example after a refresh hid the
            // chosen session), the first arrow press selects this page's top.
            gtk::gdk::Key::Up | gtk::gdk::Key::Down if selected.is_none() => current,
            gtk::gdk::Key::Up => current.saturating_sub(1),
            gtk::gdk::Key::Down => current.saturating_add(1),
            gtk::gdk::Key::Page_Up => current.saturating_sub(PAGE_SIZE),
            gtk::gdk::Key::Page_Down => current.saturating_add(PAGE_SIZE),
            gtk::gdk::Key::Home => 0,
            gtk::gdk::Key::End => count.saturating_sub(1),
            _ => return false,
        }
        .min(count.saturating_sub(1));
        if count == 0 {
            return true;
        }
        if next / PAGE_SIZE != self.page.get() {
            self.page.set(next / PAGE_SIZE);
            self.render();
        }
        if let Some(row) = self.list.row_at_index((next % PAGE_SIZE) as i32) {
            self.list.select_row(Some(&row));
            // Scroll the selected row into view while returning the focus to
            // the query, so keyboard browsing never discards the typed search.
            let search = self.search.clone();
            gtk::glib::idle_add_local_once(move || {
                row.grab_focus();
                search.grab_focus();
            });
        }
        true
    }

    fn sync_action_identity(&self, selection: Option<(&AgentSession, &RuntimeIdentity)>) {
        let next = selection.map(|(session, key)| {
            let library = self.library.borrow();
            SessionActionIdentity {
                key: key.0.clone(),
                pinned: library.snapshot().is_pinned(session.provider, &session.id),
                archived: library
                    .snapshot()
                    .is_archived(session.provider, &session.id),
                open_here: self.existing.borrow().contains(key),
            }
        });
        if *self.action_identity.borrow() == next {
            return;
        }
        *self.action_identity.borrow_mut() = next;
        // GtkButton retains both a pointer press and a delayed keyboard
        // activation across label/sensitivity changes. Unparenting unrealizes
        // the button and cancels both, so a gesture begun for A cannot operate
        // B after a refresh. Keep order and signal connections when reattaching.
        for button in [
            self.save_details.upcast_ref::<gtk::Widget>(),
            self.revert_details.upcast_ref(),
            self.archive.upcast_ref(),
            self.pin.upcast_ref(),
            self.resume.upcast_ref(),
        ] {
            button.set_sensitive(false);
            if let Some(parent) = button.parent().and_downcast::<gtk::Box>() {
                let previous = button.prev_sibling();
                parent.remove(button);
                parent.insert_child_after(button, previous.as_ref());
            }
        }
    }

    /// A background update must never turn a row number into a new selection.
    /// A detached row can return when its original provider home is restored.
    fn refresh_selection(&self) {
        if self.updating.get() {
            return;
        }
        let current = self.list.selected_row().map(|row| row.index() as usize);
        let expected = self
            .selected
            .borrow()
            .clone()
            .or_else(|| self.hidden_selection.borrow().clone());
        // Row keys are cached on the displayed page. Resolve only the candidate.
        let index = current.or_else(|| {
            let expected = expected.as_ref()?;
            self.rows
                .borrow()
                .iter()
                .position(|row| &row.key == expected)
        });
        let visible = self.visible.borrow();
        let verified = index.and_then(|index| {
            let session = visible.get(index)?;
            let key = runtime_identity(session);
            (expected.as_ref() == Some(&key.0)).then_some((session, key))
        });
        if current.is_some() != verified.is_some() {
            if verified.is_none() {
                *self.hidden_selection.borrow_mut() = expected;
            }
            let row = index
                .filter(|_| verified.is_some())
                .and_then(|i| self.list.row_at_index(i as i32));
            self.updating.set(true);
            self.list.select_row(row.as_ref());
            self.updating.set(false);
        }
        self.display_selection(verified);
    }

    fn show_selection(&self, index: Option<usize>) {
        if self.updating.get() {
            return;
        }
        let visible = self.visible.borrow();
        let session = index.and_then(|index| visible.get(index));
        self.display_selection(session.map(|session| (session, runtime_identity(session))));
    }

    fn display_selection(&self, selection: Option<(&AgentSession, RuntimeIdentity)>) {
        self.sync_action_identity(selection.as_ref().map(|(session, key)| (*session, key)));
        if self.embedded {
            self.readiness
                .set_visible(self.terminal_active.get() && selection.is_some());
            self.resume
                .set_visible(self.terminal_active.get() && selection.is_some());
        }
        let Some((session, key)) = selection else {
            self.selected.borrow_mut().take();
            self.preflight.borrow_mut().select(None);
            self.confirmation.borrow_mut().take();
            self.conflict_ack.borrow_mut().take();
            self.copy_command.set_sensitive(false);
            let hidden = self.hidden_selection.borrow().clone();
            let own_change = hidden.as_ref().and_then(|hidden| {
                self.own_change
                    .borrow()
                    .as_ref()
                    .filter(|(key, _)| key == hidden)
                    .map(|(_, explanation)| *explanation)
            });
            set_label(
                &self.readiness,
                match (&hidden, own_change) {
                    (Some(_), Some(_)) => "Your change moved the selected session out of this view",
                    (Some(_), None) => "The selected session left this view after a refresh",
                    (None, _) => "Select a session to check readiness",
                },
            );
            self.pin.set_sensitive(false);
            self.pin.set_label("☆ Pin session");
            let detail = match (&hidden, own_change) {
                (Some(_), Some(explanation)) => format!(
                    "{explanation}\n\nSelect a session to continue; nothing was selected in its place."
                ),
                (Some(_), None) => "The session you selected is no longer in this view. Another window may have archived it, or its latest state no longer matches the filters.\n\nSelect a session to continue; nothing was selected in its place.".into(),
                (None, _) => "Select a session to inspect its project and recent conversation.\n\nSearch by title, project, branch, session ID or conversation text.".into(),
            };
            set_label(&self.detail, &detail);
            self.resume.set_sensitive(false);
            self.organization_key.borrow_mut().take();
            self.organization_dirty.set(false);
            self.organization_error.borrow_mut().take();
            self.alias.set_sensitive(false);
            self.tags.set_sensitive(false);
            self.save_details.set_sensitive(false);
            self.revert_details.set_sensitive(false);
            self.archive.set_sensitive(false);
            self.updating.set(true);
            self.alias.set_text("");
            self.tags.set_text("");
            self.updating.set(false);
            self.organization_notice
                .set_text("Select a session to organize it");
            return;
        };
        *self.selected.borrow_mut() = Some(key.0.clone());
        *self.selected_native.borrow_mut() = Some((session.provider, session.id.clone()));
        self.hidden_selection.borrow_mut().take();
        if self
            .conflict_ack
            .borrow()
            .as_ref()
            .is_some_and(|ack| ack.key != key)
        {
            self.conflict_ack.borrow_mut().take();
        }
        self.sync_organization(session, &key);
        let existing = self.existing.borrow().contains(&key);
        let changed =
            self.preflight
                .borrow_mut()
                .select(if existing { None } else { Some(session) });
        if changed {
            self.confirmation.borrow_mut().take();
        }
        let preflight = self.preflight.borrow();
        let ready = preflight.ready_launch(session).is_some();
        let conflict = if existing {
            None
        } else {
            self.catalog.borrow().resume_conflict(session)
        };
        let acknowledged = conflict.is_some()
            && self
                .conflict_ack
                .borrow()
                .as_ref()
                .is_some_and(|ack| ack.key == key);
        if conflict.is_none() {
            self.conflict_ack.borrow_mut().take();
        }
        let readiness = if self.completed_activation.get() {
            "Session opened — release Enter to switch".into()
        } else if self.activation.borrow().is_some() {
            "Opening session…".into()
        } else if existing {
            "Already open in this window — switch to its terminal".into()
        } else if let (Some(warning), false) = (&conflict, acknowledged) {
            format!("⚠ {warning}")
        } else {
            match preflight.state() {
                SessionPreflightState::Idle => "Select a session to check readiness".into(),
                SessionPreflightState::Checking => "Checking project and CLI readiness…".into(),
                SessionPreflightState::Ready(launch) => format!(
                    "Ready · {}",
                    launch
                        .args
                        .get(launch.args.len().saturating_sub(3))
                        .map(String::as_str)
                        .unwrap_or(&launch.program)
                ),
                SessionPreflightState::Unavailable(error) => error.clone(),
            }
        };
        set_label(&self.readiness, &readiness);
        self.resume.set_label(if self.embedded {
            if existing {
                "Switch to terminal"
            } else if acknowledged {
                "Resume anyway"
            } else {
                "Open terminal"
            }
        } else if existing {
            "Switch to Session"
        } else if acknowledged {
            "Resume anyway"
        } else {
            "Resume in New Tab"
        });
        // The background check computes the exact command, so inspecting a
        // conversation never touches its directory or history on this thread.
        let exact = (!existing)
            .then(|| preflight.command(session).map(str::to_owned))
            .flatten();
        self.copy_command.set_sensitive(exact.is_some());
        let command = match (exact, preflight.state()) {
            (Some(command), _) => format!("Resume command: {command}"),
            (None, _) if existing => {
                "Open in this window; Switch to Session focuses its terminal".into()
            }
            (None, SessionPreflightState::Unavailable(error)) => {
                format!("Resume unavailable: {error}")
            }
            (None, _) => "Checking the resume command…".into(),
        };
        let library = self.library.borrow();
        let facts = library.snapshot().facts(session.provider, &session.id);
        let pinned = if self.embedded {
            self.shared
                .borrow()
                .rows
                .get(&key)
                .is_some_and(|r| r.pinned)
        } else {
            facts.pinned
        };
        self.updating.set(true);
        self.pin.set_active(pinned);
        self.updating.set(false);
        self.pin.set_label(if pinned {
            "★ Pinned"
        } else {
            "☆ Pin session"
        });
        let saved = facts
            .last_resumed_ms
            .map(|time| format!("Last resumed {}", age(time)))
            .unwrap_or_else(|| "Not resumed from a terminal manager yet".into());
        let pids = self.catalog.borrow().live_pids(session);
        let process = if pids.is_empty() {
            "No matching resumed CLI process observed".into()
        } else {
            format!(
                "CLI process observed: PID {} (activity is shown separately)",
                pids.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        set_label(
            &self.detail,
            &format!(
                "{}\n\n{} · {} · {}\nSession {}\nProject {}\nBranch {}\n{}\n\n{}\n\n{saved}\n\n{command}",
                if let Some(alias) = facts.alias {
                    format!("{alias}\nProvider title: {}", session.title)
                } else {
                    session.title.clone()
                },
                session.provider.label(),
                session.status.label(),
                age(session.updated_at_ms),
                session.id,
                session.cwd.display(),
                session.branch.as_deref().unwrap_or("—"),
                match &conflict {
                    Some(warning) => format!("{process}\n⚠ {warning}"),
                    None => process,
                },
                session.preview
            ),
        );
        self.resume.set_sensitive(
            (existing || ready)
                && self.activation.borrow().is_none()
                && self.confirmation.borrow().is_none()
                && !self.completed_activation.get(),
        );
        drop(library);
        drop(preflight);
        self.update_library_status();
    }

    fn sync_organization(&self, session: &AgentSession, id: &RuntimeIdentity) {
        let key = &id.0;
        let changed = self.organization_key.borrow().as_deref() != Some(key.as_str());
        if changed || (!self.organization_dirty.get() && !self.organization_is_saving()) {
            let library = self.library.borrow();
            let draft = self.organization_drafts.borrow().get(key).cloned();
            self.updating.set(true);
            if let Some(draft) = &draft {
                self.alias.set_text(&draft.alias);
                self.tags.set_text(&draft.tags);
                *self.organization_error.borrow_mut() = draft.error.clone();
            } else {
                self.alias.set_text(
                    library
                        .snapshot()
                        .alias(session.provider, &session.id)
                        .unwrap_or(""),
                );
                self.tags.set_text(
                    &library
                        .snapshot()
                        .tags(session.provider, &session.id)
                        .join(", "),
                );
                self.organization_error.borrow_mut().take();
            }
            if self.embedded && draft.is_none() {
                if let Some(row) = self.shared.borrow().rows.get(id) {
                    self.alias.set_text(&row.title);
                    self.tags.set_text(&row.tags.join(", "));
                }
            }
            self.updating.set(false);
            *self.organization_key.borrow_mut() = Some(key.clone());
            self.organization_dirty.set(draft.is_some());
        }
        self.update_organization_controls();
    }

    fn organization_is_saving(&self) -> bool {
        self.organization_key.borrow().as_ref().is_some_and(|key| {
            self.organization_saving.borrow().as_ref() == Some(key)
                || self
                    .workspace_saves
                    .borrow()
                    .values()
                    .any(|target| target == key)
        })
    }

    fn remember_organization_draft(&self) {
        if let (Some(key), Some(session)) = (
            self.organization_key.borrow().as_ref(),
            self.selected_session(),
        ) {
            self.organization_drafts.borrow_mut().insert(
                key.clone(),
                OrganizationDraft {
                    target: (session.provider, session.id.clone()),
                    alias: self.alias.text().to_string(),
                    tags: self.tags.text().to_string(),
                    error: self.organization_error.borrow().clone(),
                },
            );
        }
    }

    fn organization_changed(&self) {
        if self.updating.get() || self.organization_key.borrow().is_none() {
            return;
        }
        self.organization_dirty.set(true);
        self.organization_error.borrow_mut().take();
        self.remember_organization_draft();
        self.update_organization_controls();
    }

    fn update_organization_controls(&self) {
        let library = self.library.borrow();
        let selected = self.selected_session();
        let loaded = library.is_loaded() && library.error().is_none();
        let saving = self.organization_is_saving();
        let editable = loaded && selected.is_some() && !saving;
        // A periodic read-only reload is not a save; only pending writes
        // lock the editor, so controls no longer flicker every refresh.
        let writing = library.is_saving();
        // Validate exactly as the store will, while typing.
        let invalid = self
            .organization_dirty
            .get()
            .then(|| validate_session_details(&self.alias.text(), &self.tags.text()).err())
            .flatten();
        self.alias.set_sensitive(editable);
        self.tags.set_sensitive(editable);
        self.save_details.set_sensitive(
            editable && self.organization_dirty.get() && !writing && invalid.is_none(),
        );
        self.revert_details
            .set_sensitive(selected.is_some() && self.organization_dirty.get() && !saving);
        self.archive
            .set_sensitive(editable && !writing && !self.organization_dirty.get());
        let archived = selected.as_ref().is_some_and(|session| {
            library
                .snapshot()
                .facts(session.provider, &session.id)
                .archived
        });
        self.archive.set_label(if archived {
            "Restore to active"
        } else {
            "Archive locally"
        });
        let message = if saving {
            "Saving organization…"
        } else if self.organization_dirty.get() {
            "Unsaved changes · Save or Revert before archiving"
        } else {
            "Names, tags and archive are shared across all four terminals"
        };
        if let Some(error) = library.error() {
            self.organization_notice.set_text(error);
        } else if let Some(error) = invalid.as_ref() {
            self.organization_notice.set_text(error);
        } else if let Some(error) = self.organization_error.borrow().as_ref() {
            self.organization_notice.set_text(error);
        } else {
            self.organization_notice.set_text(message);
        }
    }

    fn save_organization(&self) {
        self.finish_organization_save();
        let Some(session) = self.selected_session() else {
            return;
        };
        let id = runtime_identity(&session);
        if !self.save_details.is_sensitive()
            || self.organization_key.borrow().as_ref() != Some(&id.0)
            || self.organization_is_saving()
        {
            return;
        }
        if self.embedded {
            if let Err(error) = validate_session_details(&self.alias.text(), &self.tags.text()) {
                self.organization_notice.set_text(&error);
                return;
            }
            let mut change = jterm_core::agent_workspace::WorkspaceOrganization::new(id.clone());
            change.title = Some(if self.alias.text().trim().is_empty() {
                session.title
            } else {
                self.alias.text().trim().to_string()
            });
            let mut tags: Vec<_> = self
                .tags
                .text()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            tags.sort();
            tags.dedup();
            change.tags = Some(tags);
            let result = self.shared.borrow_mut().organize(vec![change]);
            match result {
                Ok(request) => {
                    self.workspace_saves.borrow_mut().insert(request, id.0);
                    self.organization_error.borrow_mut().take();
                    self.remember_organization_draft();
                }
                Err(error) => {
                    *self.organization_error.borrow_mut() = Some(error);
                    self.remember_organization_draft();
                }
            }
            self.update_organization_controls();
            return;
        }
        let result = self.library.borrow_mut().set_details(
            session.provider,
            &session.id,
            self.alias.text().as_str(),
            self.tags.text().as_str(),
        );
        match result {
            Ok(()) => {
                *self.organization_saving.borrow_mut() = Some(id.0);
                self.record_own_change(&session, DETAILS_OUT_OF_VIEW);
                self.update_organization_controls();
            }
            Err(error) => {
                *self.organization_error.borrow_mut() = Some(error);
                self.remember_organization_draft();
                self.update_organization_controls();
            }
        }
    }

    fn finish_workspace_save(&self, request: u64, result: Result<(), String>) {
        let Some(key) = self.workspace_saves.borrow_mut().remove(&request) else {
            return;
        };
        self.settle_organization_draft(key, result.err());
        self.update_organization_controls();
    }

    fn finish_organization_save(&self) {
        // A failed write stays in `error()` even if a reload finished first.
        if self.library.borrow().is_saving() {
            return;
        }
        let Some(key) = self.organization_saving.borrow_mut().take() else {
            return;
        };
        let error = self.library.borrow().error().map(str::to_owned);
        self.settle_organization_draft(key, error);
    }

    fn settle_organization_draft(&self, key: String, error: Option<String>) {
        if error.is_none() {
            self.organization_drafts.borrow_mut().remove(&key);
            if self.organization_key.borrow().as_ref() == Some(&key) {
                self.organization_dirty.set(false);
                self.organization_error.borrow_mut().take();
            }
        } else {
            if let Some(draft) = self.organization_drafts.borrow_mut().get_mut(&key) {
                draft.error.clone_from(&error);
            }
            if self.organization_key.borrow().as_ref() == Some(&key) {
                *self.organization_error.borrow_mut() = error;
            }
        }
    }

    fn revert_organization(&self) {
        if self.organization_is_saving() {
            return;
        }
        if let Some(key) = self.organization_key.borrow().as_ref() {
            self.organization_drafts.borrow_mut().remove(key);
        }
        self.organization_dirty.set(false);
        self.organization_error.borrow_mut().take();
        if let Some(session) = self.selected_session() {
            self.sync_organization(&session, &runtime_identity(&session));
        }
    }

    fn archive_selected(&self) {
        if self.embedded {
            let Some(session) = self.selected_session() else {
                return;
            };
            if !self.archive.is_sensitive() {
                return;
            }
            let id = runtime_identity(&session);
            let archived = self
                .shared
                .borrow()
                .rows
                .get(&id)
                .is_some_and(|r| r.archived);
            let mut change = jterm_core::agent_workspace::WorkspaceOrganization::new(id);
            change.archived = Some(!archived);
            if let Err(error) = self.shared.borrow_mut().organize(vec![change]) {
                self.organization_notice.set_text(&error);
            }
            return;
        }
        if !self.archive.is_sensitive() {
            return;
        }
        let Some(session) = self.selected_session() else {
            return;
        };
        let archived = self
            .library
            .borrow()
            .snapshot()
            .facts(session.provider, &session.id)
            .archived;
        let result =
            self.library
                .borrow_mut()
                .set_archived(session.provider, &session.id, !archived);
        match result {
            Ok(()) => self.record_own_change(
                &session,
                if archived {
                    RESTORED_OUT_OF_VIEW
                } else {
                    ARCHIVED_OUT_OF_VIEW
                },
            ),
            Err(error) => *self.organization_error.borrow_mut() = Some(error),
        }
        self.update_library_status();
    }

    /// Remember why the user's own change may move `session` out of the
    /// view, so the detail pane can say so instead of blaming a refresh.
    fn record_own_change(&self, session: &AgentSession, explanation: &'static str) {
        *self.own_change.borrow_mut() = Some((identity(session), explanation));
    }
    /// Redraw library-dependent controls only when their inputs changed. The
    /// tick polls every 100 ms; an idle manager does no widget work.
    fn sync_library_status(&self) {
        let state = {
            let library = self.library.borrow();
            LibraryUiState {
                loaded: library.is_loaded(),
                saving: library.is_saving(),
                error: library.error().map(str::to_owned),
                pinned: library.snapshot().pinned_count(),
            }
        };
        // A save started here must be settled even when it leaves every
        // displayed fact unchanged (for example, re-saving the same name).
        let settling = self.organization_saving.borrow().is_some() || self.bulk.is_settling();
        if settling || self.library_ui.borrow().as_ref() != Some(&state) {
            *self.library_ui.borrow_mut() = Some(state);
            self.update_library_status();
        }
    }

    fn update_library_status(&self) {
        // An acknowledged save can leave the snapshot unchanged (for example,
        // editing a name and then restoring its original text). Such a poll
        // does not request a repaint, but still completes this editor's save.
        self.finish_organization_save();
        let library = self.library.borrow();
        let loaded = library.is_loaded();
        let busy = library.is_saving();
        let message = if let Some(error) = library.error() {
            format!("Saved sessions unavailable: {error}")
        } else if !loaded {
            "Loading saved sessions…".into()
        } else if busy {
            "Saving session library…".into()
        } else {
            format!(
                "{} pinned · Shared across terminals",
                library.snapshot().pinned_count()
            )
        };
        if self.library_status.text().as_str() != message {
            self.library_status.set_text(&message);
            self.library_status.set_tooltip_text(Some(&message));
        }
        self.saved_view.set_sensitive(loaded);
        self.pinned_first.set_sensitive(loaded);
        self.pin.set_sensitive(
            loaded && !busy && library.error().is_none() && self.selected.borrow().is_some(),
        );
        drop(library);
        self.update_organization_controls();
        self.update_batch_controls();
    }

    fn toggle_pin(&self) {
        if self.updating.get() {
            return;
        }
        let session = self.selected_session();
        let Some(session) = session else {
            return;
        };
        let pinned = self.pin.is_active();
        if self.embedded {
            let mut change =
                jterm_core::agent_workspace::WorkspaceOrganization::new(runtime_identity(&session));
            change.pinned = Some(pinned);
            if let Err(error) = self.shared.borrow_mut().organize(vec![change]) {
                self.notice.set_text(&error);
            }
            return;
        }
        let result = self
            .library
            .borrow_mut()
            .set_pinned(session.provider, &session.id, pinned);
        if let Err(error) = result {
            set_label(&self.library_status, &error);
        } else {
            if !pinned {
                self.record_own_change(&session, UNPINNED_OUT_OF_VIEW);
            }
            self.update_library_status();
        }
    }

    /// Copy the exact command a resume runs, including a provider-home
    /// override. It comes from the background readiness check.
    fn copy_resume_command(&self) {
        let Some(session) = self.selected_session() else {
            return;
        };
        let command = self.preflight.borrow().command(&session).map(str::to_owned);
        match command {
            Some(command) => {
                self.copy_command.clipboard().set_text(&command);
                self.notice.set_text("Copied the resume command.");
            }
            None => self
                .notice
                .set_text("The resume command is still being checked."),
        }
    }

    /// Escape leaves an editor, then cancels a pending live-session warning,
    /// then warns once about unsaved name/tag drafts. Only otherwise does it
    /// close the manager. Returns whether the manager should stay open.
    fn escape_keeps_open(&self) -> bool {
        let focus = self
            .window
            .upgrade()
            .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window));
        let editing = focus.is_some_and(|focus| {
            [
                self.alias.upcast_ref::<gtk::Widget>(),
                self.tags.upcast_ref(),
                self.bulk.tag.upcast_ref(),
            ]
            .iter()
            .any(|editor| focus == **editor || focus.is_ancestor(*editor))
        });
        if editing {
            self.search.grab_focus();
            return true;
        }
        if self.conflict_ack.borrow_mut().take().is_some() {
            // A "Resume anyway" may already be waiting for its launch check.
            self.confirmation.borrow_mut().take();
            self.notice.set_text("Resume cancelled.");
            self.refresh_selection();
            return true;
        }
        if !self.organization_drafts.borrow().is_empty() && !self.escape_armed.replace(true) {
            self.notice.set_text(
                "Unsaved session names or tags. Press Esc again to close and discard them.",
            );
            return true;
        }
        false
    }

    /// Space on a focused session row toggles its batch checkbox. It never
    /// activates (resumes) the row.
    fn toggle_focused_batch_check(&self) -> bool {
        let Some(index) = self.list.selected_row().map(|row| row.index() as usize) else {
            return false;
        };
        let rows = self.rows.borrow();
        let Some(row) = rows.get(index) else {
            return false;
        };
        row.checked.set_active(!row.checked.is_active());
        true
    }

    fn selected_session(&self) -> Option<AgentSession> {
        let visible = self.visible.borrow();
        let index = selection_position(
            visible.iter(),
            self.selected.borrow().as_deref(),
            self.selected_native.borrow().as_ref(),
        )?;
        Some(visible[index].clone())
    }

    fn dispatch_activation(&self, session: AgentSession, launch: Option<SessionLaunch>) {
        let launch = if launch.is_some() {
            match jterm_core::agent_workspace::managed_launch(&session) {
                Ok(launch) => Some(launch),
                Err(error) => {
                    self.notice.set_text(&error);
                    self.abandon_confirmation();
                    return;
                }
            }
        } else {
            None
        };
        let key = runtime_identity(&session);
        let title = jterm_core::review_input::safe_inline_display(
            &format!(
                "{} · {}",
                session.provider.label(),
                self.library.borrow().snapshot().display_title(
                    session.provider,
                    &session.id,
                    &session.title
                )
            ),
            192,
        );
        let (completion, result) = mpsc::channel();
        *self.activation.borrow_mut() = Some(Activation {
            key: key.clone(),
            existing: launch.is_none(),
            result,
        });
        // A "Resume anyway" covered exactly this attempt.
        self.confirmation.borrow_mut().take();
        self.conflict_ack.borrow_mut().take();
        self.resume.set_sensitive(false);
        set_label(&self.readiness, "Opening session…");
        (self.launch)(ResumeRequest {
            runtime_key: runtime_identity(&session),
            provider: session.provider,
            id: session.id,
            title,
            launch,
            completion,
        });
    }

    fn poll_activation(&self) {
        let outcome = {
            let pending = self.activation.borrow();
            pending
                .as_ref()
                .and_then(|pending| match pending.result.try_recv() {
                    Ok(result) => Some((pending.key.clone(), pending.existing, result)),
                    Err(mpsc::TryRecvError::Disconnected) => Some((
                        pending.key.clone(),
                        pending.existing,
                        Err("The terminal window could not finish opening this session.".into()),
                    )),
                    Err(mpsc::TryRecvError::Empty) => None,
                })
        };
        if let Some((key, existing, result)) = outcome {
            self.activation.borrow_mut().take();
            match result {
                Ok(()) => {
                    if !self.embedded {
                        self.existing.borrow_mut().insert(key);
                    }
                    self.completed_activation.set(true);
                    set_label(&self.readiness, "Session opened — release Enter to switch");
                    self.close_when_released();
                }
                Err(error) => {
                    if existing {
                        self.existing.borrow_mut().remove(&key);
                    }
                    self.notice.set_text(&error);
                    self.preflight.borrow_mut().refresh();
                    self.refresh_selection();
                }
            }
        }
    }

    fn close_when_released(&self) {
        let window = self.window.clone();
        let embedded = self.embedded;
        let resume = self.resume.clone();
        let down = self.enter_down.clone();
        let completed = self.completed_activation.clone();
        // The shared ownership controller queues physical-release settlement
        // before this idle, so focus transfer cannot invalidate that release.
        gtk::glib::idle_add_local_once(move || {
            if completed.get() && !down.get() {
                if embedded {
                    completed.set(false);
                    resume.set_sensitive(true);
                } else if let Some(window) = window.upgrade() {
                    window.close();
                }
            }
        });
    }

    /// End a pending resume that did not launch. A "Resume anyway" covered
    /// only that attempt, so the next Resume shows the warning again.
    fn abandon_confirmation(&self) {
        self.confirmation.borrow_mut().take();
        self.conflict_ack.borrow_mut().take();
    }

    fn poll_confirmation(&self) {
        if self.activation.borrow().is_some() {
            return;
        }
        let Some(key) = self.confirmation.borrow().clone() else {
            return;
        };
        let Some(session) = self.selected_session() else {
            self.abandon_confirmation();
            return;
        };
        if key != runtime_identity(&session) {
            self.abandon_confirmation();
            return;
        }
        let ready = self.preflight.borrow().ready_launch(&session).cloned();
        if let Some(launch) = ready {
            self.dispatch_activation(session, Some(launch));
        } else if let SessionPreflightState::Unavailable(error) = self.preflight.borrow().state() {
            self.notice.set_text(error);
            self.abandon_confirmation();
        }
    }

    fn resume_selected(&self) {
        if self.activation.borrow().is_some()
            || self.confirmation.borrow().is_some()
            || self.completed_activation.get()
        {
            return;
        }
        let Some(session) = self.selected_session() else {
            return;
        };
        let key = runtime_identity(&session);
        let existing = self.existing.borrow().contains(&key);
        if !existing && !jterm_core::agent_workspace::managed_session_running(&session) {
            if let Some(warning) = self.catalog.borrow().resume_conflict(&session) {
                let state = self.conflict_ack.borrow().clone();
                match state {
                    // Key repeat from the press that showed the warning, or
                    // the second click of a double-click: not yet read.
                    Some(ack)
                        if ack.key == key
                            && (ack.held
                                || ack.armed_at.elapsed() < SESSION_RESUME_ANYWAY_DELAY) =>
                    {
                        return
                    }
                    Some(ack) if ack.key == key => {}
                    _ => {
                        *self.conflict_ack.borrow_mut() = Some(ConflictAck {
                            key,
                            held: self.enter_down.get(),
                            armed_at: Instant::now(),
                        });
                        self.notice.set_text(&format!(
                            "{warning} Choose Resume anyway to start another CLI, or switch to the running one."
                        ));
                        self.refresh_selection();
                        return;
                    }
                }
            }
        }
        crate::enter_ownership::claim_held();
        if existing {
            self.dispatch_activation(session, None);
        } else {
            *self.confirmation.borrow_mut() = Some(key);
            self.preflight.borrow_mut().refresh();
            self.refresh_selection();
        }
    }
}

#[cfg(test)]
fn show_inner(
    parent: &impl IsA<gtk::Window>,
    current_directory: Option<PathBuf>,
    library: Rc<RefCell<SessionLibraryStore>>,
    existing: HashSet<RuntimeIdentity>,
    launch: impl Fn(ResumeRequest) + 'static,
    auto_scan: bool,
) {
    if let Some(window) = MANAGER_WINDOW.with(|slot| slot.borrow().upgrade()) {
        if window.transient_for().as_ref() == Some(parent.as_ref()) {
            window.present();
            return;
        }
    }
    let _ = build(
        parent,
        current_directory,
        library,
        existing,
        launch,
        auto_scan,
        false,
    );
}

fn build(
    parent: &impl IsA<gtk::Window>,
    current_directory: Option<PathBuf>,
    library: Rc<RefCell<SessionLibraryStore>>,
    existing: HashSet<RuntimeIdentity>,
    launch: impl Fn(ResumeRequest) + 'static,
    auto_scan: bool,
    embedded: bool,
) -> Sidebar {
    let window = if embedded {
        parent.as_ref().clone()
    } else {
        gtk::Window::builder()
            .title("Agent Manager")
            .default_width(1180)
            .default_height(780)
            .transient_for(parent)
            .modal(true)
            .destroy_with_parent(true)
            .build()
    };
    if !embedded {
        MANAGER_WINDOW.with(|slot| slot.borrow_mut().set(Some(&window)));
    }
    let root = gtk::Box::new(gtk::Orientation::Vertical, 12);
    root.set_margin_top(18);
    root.set_margin_bottom(18);
    root.set_margin_start(18);
    root.set_margin_end(18);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let heading = gtk::Label::new(Some("Agent Manager"));
    heading.add_css_class("title-1");
    heading.set_hexpand(true);
    heading.set_xalign(0.0);
    let refresh = gtk::Button::with_label("Refresh");
    refresh.set_tooltip_text(Some("Rescan local session history"));
    let close = gtk::Button::with_label("Close");
    header.append(&heading);
    header.append(&refresh);
    header.append(&close);
    root.append(&header);
    let overview = gtk::Label::new(Some("Discovering conversations…"));
    overview.set_xalign(0.0);
    root.append(&overview);
    let quick_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let quick_views = SessionQuickView::ALL
        .into_iter()
        .map(|view| {
            let button = gtk::Button::with_label(view.label());
            button.set_hexpand(true);
            button.set_tooltip_text(Some(match view {
                SessionQuickView::All => "Active sessions in the current search and project scope",
                SessionQuickView::NeedsInput => "Sessions whose latest saved event needed input",
                SessionQuickView::Live => "Sessions with a currently observed CLI process",
                SessionQuickView::Pinned => "Pinned active sessions in the current scope",
                SessionQuickView::Archived => "Locally archived sessions; restore them at any time",
            }));
            quick_row.append(&button);
            (view, button)
        })
        .collect::<Vec<_>>();
    root.append(&quick_row);
    let filters = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("Search names or conversation · tag:review · provider:codex · -is:archived · \"exact phrase\""));
    search.set_hexpand(true);
    let provider = gtk::DropDown::from_strings(&["All providers", "Codex", "Claude"]);
    provider.set_tooltip_text(Some("Filter by agent provider"));
    let status = gtk::DropDown::from_strings(&[
        "All states",
        SessionStatus::Working.label(),
        SessionStatus::Waiting.label(),
        SessionStatus::Idle.label(),
        SessionStatus::Unknown.label(),
        // Provider-owned archive, distinct from the local Archived view.
        "Archived by provider",
    ]);
    status.set_tooltip_text(Some("Filter by the latest recorded session state"));
    let live_only = gtk::CheckButton::with_label("Live CLI");
    live_only.set_tooltip_text(Some("Only sessions with a matching currently observed CLI process; recorded activity remains separate"));
    root.append(&search);
    let project_only = gtk::CheckButton::with_label("Current directory + subfolders");
    project_only.set_sensitive(current_directory.is_some());
    project_only.set_tooltip_text(Some(
        &current_directory
            .as_ref()
            .map(|path| format!("Only sessions in {} and its subdirectories", path.display()))
            .unwrap_or_else(|| {
                "No local working directory is available for the active pane".into()
            }),
    ));
    // Index order matches `render_view`'s mapping and the shared labels.
    let sort_labels = SessionSort::ALL.map(SessionSort::label);
    let sort = gtk::DropDown::from_strings(&sort_labels);
    sort.set_tooltip_text(Some("Order matching sessions"));
    let clear = gtk::Button::with_label("Clear filters");
    clear.add_css_class("flat");
    filters.append(&provider);
    filters.append(&status);
    filters.append(&live_only);
    filters.append(&project_only);
    root.append(&filters);
    let project_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let project_label = gtk::Label::new(Some("Project"));
    let project = gtk::DropDown::from_strings(&["All projects"]);
    project.set_hexpand(true);
    project.set_enable_search(true);
    project.update_property(&[gtk::accessible::Property::Label("Session project filter")]);
    project.set_tooltip_text(Some("Browse a project directory and its subdirectories"));
    let project_factory = gtk::SignalListItemFactory::new();
    project_factory.connect_setup(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        label.set_max_width_chars(52);
        item.set_child(Some(&label));
    });
    project_factory.connect_bind(|_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let value = item
            .item()
            .unwrap()
            .downcast::<gtk::StringObject>()
            .unwrap();
        let label = item.child().unwrap().downcast::<gtk::Label>().unwrap();
        label.set_text(&value.string());
        label.set_tooltip_text(Some(&value.string()));
    });
    project.set_factory(Some(&project_factory));
    project.set_list_factory(Some(&project_factory));
    let archive_labels = SessionArchiveFilter::ALL.map(SessionArchiveFilter::label);
    let archive_view = gtk::DropDown::from_strings(&archive_labels);
    let kind_scope =
        gtk::DropDown::from_strings(&ConversationScope::ALL.map(ConversationScope::label));
    kind_scope.update_property(&[gtk::accessible::Property::Label("Conversation type")]);
    kind_scope.set_tooltip_text(Some("Filter conversations and indexed history by type"));
    archive_view.set_tooltip_text(Some("Local organization shared across terminals"));
    archive_view.update_property(&[gtk::accessible::Property::Label("Session archive view")]);
    project_row.append(&project_label);
    project_row.append(&project);
    project_row.append(&archive_view);
    root.append(&project_row);
    let saved_filters = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let saved_view =
        gtk::DropDown::from_strings(&["All sessions", "★ Pinned only", "Recently resumed only"]);
    saved_view.set_tooltip_text(Some("Saved metadata shared across all four terminals"));
    let pinned_first = gtk::CheckButton::with_label("Pinned first");
    pinned_first.set_active(true);
    pinned_first.set_tooltip_text(Some("Prioritize pins only for an empty best-match search"));
    let library_status = gtk::Label::new(Some("Loading saved sessions…"));
    library_status.set_hexpand(true);
    library_status.set_xalign(0.0);
    library_status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    library_status.add_css_class("dim-label");
    saved_filters.append(&saved_view);
    saved_filters.append(&pinned_first);
    saved_filters.append(&sort);
    saved_filters.append(&clear);
    saved_filters.append(&library_status);
    root.append(&saved_filters);
    let bulk = session_bulk::SessionBulk::new();
    root.append(&bulk.root);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    // A click only selects and inspects. Resuming needs Enter, a double
    // click or the Resume button, never a single click on a row.
    list.set_activate_on_single_click(embedded);
    list.add_css_class("navigation-sidebar");
    let list_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(330)
        .vexpand(true)
        .child(&list)
        .build();
    let detail = gtk::Label::new(None);
    detail.set_xalign(0.0);
    detail.set_yalign(0.0);
    detail.set_wrap(true);
    detail.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    detail.set_selectable(true);
    detail.set_margin_start(16);
    detail.set_margin_end(12);
    detail.set_margin_top(12);
    detail.set_margin_bottom(12);
    let inspector = gtk::Box::new(gtk::Orientation::Vertical, 12);
    inspector.set_margin_start(16);
    inspector.set_margin_end(12);
    inspector.set_margin_top(12);
    let organization_heading = gtk::Label::new(Some("Organize session"));
    organization_heading.set_xalign(0.0);
    organization_heading.add_css_class("heading");
    inspector.append(&organization_heading);
    let organization_fields = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(6)
        .column_homogeneous(true)
        .build();
    let alias_label = gtk::Label::new(Some("Display name"));
    alias_label.set_xalign(0.0);
    alias_label.add_css_class("dim-label");
    organization_fields.attach(&alias_label, 0, 0, 1, 1);
    let alias = gtk::Entry::new();
    // Characters cap the field; the byte limit is checked while typing.
    alias.set_max_length(SESSION_ALIAS_MAX_BYTES as i32);
    alias.set_hexpand(true);
    alias.update_property(&[gtk::accessible::Property::Label("Session display name")]);
    alias.set_placeholder_text(Some("Use the original title when empty"));
    alias.set_tooltip_text(Some(&format!(
        "A local display name shared across your four terminals; up to {SESSION_ALIAS_MAX_BYTES} UTF-8 bytes"
    )));
    organization_fields.attach(&alias, 0, 1, 1, 1);
    let tags_label = gtk::Label::new(Some("Tags"));
    tags_label.set_xalign(0.0);
    tags_label.add_css_class("dim-label");
    organization_fields.attach(&tags_label, 1, 0, 1, 1);
    let tags = gtk::Entry::new();
    tags.set_max_length(((SESSION_TAG_MAX_BYTES + 2) * SESSION_TAG_LIMIT) as i32);
    tags.set_hexpand(true);
    tags.update_property(&[gtk::accessible::Property::Label("Session tags")]);
    tags.set_placeholder_text(Some("frontend, review, urgent"));
    tags.set_tooltip_text(Some(&format!(
        "Separate up to {SESSION_TAG_LIMIT} tags of {SESSION_TAG_MAX_BYTES} UTF-8 bytes with commas; search with tag:review"
    )));
    organization_fields.attach(&tags, 1, 1, 1, 1);
    inspector.append(&organization_fields);
    let organization_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let save_details = gtk::Button::with_label("Save");
    save_details.add_css_class("suggested-action");
    let revert_details = gtk::Button::with_label("Revert");
    let archive = gtk::Button::with_label("Archive locally");
    archive.set_tooltip_text(Some(
        "Hide this session from the active view. Its conversation remains available to restore.",
    ));
    organization_actions.append(&save_details);
    organization_actions.append(&revert_details);
    organization_actions.append(&archive);
    inspector.append(&organization_actions);
    let organization_notice = gtk::Label::new(None);
    organization_notice.set_xalign(0.0);
    organization_notice.set_wrap(true);
    organization_notice.add_css_class("dim-label");
    inspector.append(&organization_notice);
    inspector.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let detail_heading = gtk::Label::new(Some("Session & recent conversation"));
    detail_heading.set_xalign(0.0);
    detail_heading.add_css_class("heading");
    inspector.append(&detail_heading);
    detail.set_margin_start(0);
    detail.set_margin_end(0);
    detail.set_margin_top(0);
    inspector.append(&detail);
    let details_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&inspector)
        .build();
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    let list_column = gtk::Box::new(gtk::Orientation::Vertical, 6);
    list_column.append(&list_scroll);
    let pager = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let previous_page = gtk::Button::with_label("Previous");
    let next_page = gtk::Button::with_label("Next");
    previous_page.set_tooltip_text(Some("Previous 80 matching sessions (Page Up)"));
    next_page.set_tooltip_text(Some("Next 80 matching sessions (Page Down)"));
    let page_label = gtk::Label::new(None);
    page_label.set_hexpand(true);
    page_label.add_css_class("dim-label");
    pager.append(&previous_page);
    pager.append(&page_label);
    pager.append(&next_page);
    list_column.append(&pager);
    paned.set_start_child(Some(&list_column));
    paned.set_end_child(Some(&details_scroll));
    paned.set_position(520);
    paned.set_vexpand(true);
    root.append(&paned);
    let notice = gtk::Label::new(None);
    notice.set_xalign(0.0);
    notice.set_wrap(true);
    notice.add_css_class("dim-label");
    root.append(&notice);
    let resume = gtk::Button::with_label("Resume in New Tab");
    resume.add_css_class("suggested-action");
    let copy_command = gtk::Button::with_label("Copy command");
    copy_command.set_tooltip_text(Some(
        "Copy the exact resume command, including a provider home override",
    ));
    copy_command.set_sensitive(false);
    let pin = gtk::ToggleButton::with_label("☆ Pin session");
    let readiness = gtk::Label::new(Some("Select a session to check readiness"));
    readiness.set_hexpand(true);
    readiness.set_xalign(0.0);
    readiness.set_wrap(true);
    readiness.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    readiness.add_css_class("dim-label");
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    actions.append(&pin);
    actions.append(&readiness);
    actions.append(&copy_command);
    actions.append(&resume);
    root.append(&actions);
    let supplemental = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let codex_scope = gtk::ToggleButton::new();
    if embedded {
        // Keep one permanent navigation column. Advanced organization lives in
        // a native popover, while activation stays in the main workspace.
        while let Some(child) = root.first_child() {
            root.remove(&child);
        }
        root.add_css_class("agent-workspace-navigation");
        root.set_spacing(6);
        root.set_margin_top(8);
        root.set_margin_bottom(8);
        root.set_margin_start(2);
        root.set_margin_end(2);
        heading.set_text("Conversations");
        heading.remove_css_class("title-1");
        heading.add_css_class("heading");
        header.remove(&close);
        header.set_spacing(2);
        refresh.set_icon_name("view-refresh-symbolic");
        refresh.add_css_class("flat");
        refresh.update_property(&[gtk::accessible::Property::Label("Refresh conversations")]);
        let options = gtk::MenuButton::new();
        options.set_icon_name("view-more-symbolic");
        options.set_tooltip_text(Some("Filters and session details"));
        let options_popover = gtk::Popover::new();
        let options_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        options_box.set_margin_top(12);
        options_box.set_margin_bottom(12);
        options_box.set_margin_start(12);
        options_box.set_margin_end(12);
        options_box.set_width_request(430);
        filters.set_orientation(gtk::Orientation::Vertical);
        saved_filters.set_orientation(gtk::Orientation::Vertical);
        saved_view.set_model(Some(&gtk::StringList::new(&["Any pin", "Pinned only"])));
        sort.set_visible(false);
        pinned_first.set_visible(false);
        options_box.append(&filters);
        options_box.append(&saved_filters);
        project_row.remove(&archive_view);
        saved_filters.remove(&saved_view);
        saved_filters.remove(&clear);
        bulk.root.set_visible(false);
        options_box.append(&bulk.root);
        paned.set_end_child(None::<&gtk::Widget>);
        details_scroll.set_min_content_height(280);
        details_scroll.set_max_content_height(500);
        options_box.append(&details_scroll);
        actions.remove(&pin);
        actions.remove(&copy_command);
        options_box.append(&pin);
        options_box.append(&copy_command);
        options_popover.set_child(Some(&options_box));
        options.set_popover(Some(&options_popover));
        header.append(&options);
        root.append(&header);
        search.set_placeholder_text(Some("Search…"));
        root.append(&search);
        project_row.remove(&project_label);
        let codex_label = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        codex_label.append(&gtk::Image::from_icon_name("utilities-terminal-symbolic"));
        codex_label.append(&gtk::Label::new(Some("Codex CLI")));
        codex_scope.set_child(Some(&codex_label));
        codex_scope.add_css_class("codex-scope");
        codex_scope.update_property(&[gtk::accessible::Property::Label(
            "Show Codex CLI conversations",
        )]);
        codex_scope.set_tooltip_text(Some(
            "Show Codex CLI conversations in this project and search. Toggle again to restore the previous type and provider.",
        ));
        project_row.append(&codex_scope);
        root.append(&project_row);
        let scope_row = gtk::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(3)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk::SelectionMode::None)
            .build();
        scope_row.append(&kind_scope);
        scope_row.append(&archive_view);
        scope_row.append(&saved_view);
        root.append(&scope_row);
        quick_row.set_spacing(2);
        // Full filters remain in the menu. These three primary views fit the
        // 237 px sidebar without widening the terminal canvas.
        for (view, button) in &quick_views {
            button.add_css_class("flat");
            button.set_visible(matches!(
                view,
                SessionQuickView::All | SessionQuickView::NeedsInput | SessionQuickView::Live
            ));
            button.set_label(match view {
                SessionQuickView::All => "All activity",
                SessionQuickView::NeedsInput => "Needs you",
                SessionQuickView::Live => "Running",
                _ => view.label(),
            });
        }
        root.append(&quick_row);
        clear.add_css_class("flat");
        clear.set_halign(gtk::Align::Start);
        clear.set_visible(false);
        root.append(&clear);
        root.append(&supplemental);
        paned.set_start_child(None::<&gtk::Widget>);
        list_scroll.set_min_content_width(190);
        list_scroll.set_min_content_height(160);
        list_column.set_visible(false);
        root.append(&list_column);
        supplemental.set_vexpand(true);
        overview.set_ellipsize(gtk::pango::EllipsizeMode::End);
        overview.add_css_class("dim-label");
        overview.set_visible(false);
        root.append(&overview);
        notice.set_lines(2);
        notice.set_ellipsize(gtk::pango::EllipsizeMode::End);
        root.append(&notice);
        readiness.set_lines(2);
        readiness.set_ellipsize(gtk::pango::EllipsizeMode::End);
        actions.remove(&readiness);
        root.append(&readiness);
        actions.remove(&resume);
        resume.set_label("Open selected conversation");
        root.append(&resume);
    } else {
        window.set_child(Some(&root));
    }
    let manager = Rc::new(Manager {
        embedded,
        terminal_active: Cell::new(true),
        shared: RefCell::new(super::workspace_cli::SharedCli::new()),
        navigation: RefCell::new(None),
        bulk,
        window: window.downgrade(),
        library,
        existing: RefCell::new(existing),
        preflight: RefCell::new(SessionPreflight::new()),
        confirmation: RefCell::new(None),
        activation: RefCell::new(None),
        enter_down: Rc::new(Cell::new(false)),
        completed_activation: Rc::new(Cell::new(false)),
        saved_view,
        archive_view,
        kind_scope,
        codex_scope,
        previous_scope: Cell::new(None),
        quick_views,
        project,
        project_paths: RefCell::new(Vec::new()),
        supplemental_projects: RefCell::new(Vec::new()),
        project_labels: RefCell::new(Vec::new()),
        selected_project: RefCell::new(None),
        alias,
        tags,
        save_details,
        revert_details,
        organization_notice,
        organization_key: RefCell::new(None),
        organization_dirty: Cell::new(false),
        organization_drafts: RefCell::new(HashMap::new()),
        organization_saving: RefCell::new(None),
        workspace_saves: RefCell::new(HashMap::new()),
        organization_error: RefCell::new(None),
        action_identity: RefCell::new(None),
        archive,
        pinned_first,
        pin,
        library_status,
        readiness,
        scanner: RefCell::new(SessionScanner::new()),
        catalog: RefCell::new(SessionCatalog {
            sessions: Vec::new(),
            warnings: Vec::new(),
            ..Default::default()
        }),
        visible: RefCell::new(Vec::new()),
        search_index: RefCell::new(SessionSearchIndex::default()),
        rows: RefCell::new(Vec::new()),
        matched: RefCell::new(Vec::new()),
        page: Cell::new(0),
        updating: Cell::new(false),
        current_directory,
        list_scroll,
        project_only,
        sort,
        clear,
        previous_page,
        next_page,
        page_label,
        refresh_notice: RefCell::new(None),
        list,
        search,
        provider,
        status,
        live_only,
        overview,
        notice,
        detail,
        resume,
        refresh,
        selected: RefCell::new(None),
        selected_native: RefCell::new(None),
        hidden_selection: RefCell::new(None),
        own_change: RefCell::new(None),
        conflict_ack: RefCell::new(None),
        copy_command,
        escape_armed: Cell::new(false),
        library_ui: RefCell::new(None),
        launch: Box::new(launch),
    });
    manager.bulk.connect(&manager);
    for (view, button) in &manager.quick_views {
        let weak = Rc::downgrade(&manager);
        let view = *view;
        button.connect_clicked(move |_| {
            if let Some(manager) = weak.upgrade() {
                manager.set_quick_view(view);
            }
        });
    }
    let weak = Rc::downgrade(&manager);
    manager.project.connect_selected_notify(move |project| {
        if let Some(manager) = weak.upgrade() {
            if manager.updating.get() {
                return;
            }
            *manager.selected_project.borrow_mut() = project
                .selected()
                .checked_sub(1)
                .and_then(|index| manager.project_paths.borrow().get(index as usize).cloned());
            manager.updating.set(true);
            manager.project_only.set_active(false);
            manager.updating.set(false);
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.archive_view.connect_selected_notify(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.codex_scope.connect_toggled(move |button| {
        if let Some(manager) = weak.upgrade() {
            manager.toggle_codex_scope(button.is_active());
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.kind_scope.connect_selected_notify(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    for entry in [&manager.alias, &manager.tags] {
        let weak = Rc::downgrade(&manager);
        entry.connect_changed(move |_| {
            if let Some(manager) = weak.upgrade() {
                manager.organization_changed();
            }
        });
    }
    let weak = Rc::downgrade(&manager);
    manager.save_details.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.save_organization();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.revert_details.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.revert_organization();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.archive.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.archive_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.search.connect_changed(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.provider.connect_selected_notify(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.status.connect_selected_notify(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.live_only.connect_toggled(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.project_only.connect_toggled(move |_| {
        if let Some(manager) = weak.upgrade() {
            if manager.updating.get() {
                return;
            }
            if manager.project_only.is_active() {
                manager.updating.set(true);
                manager.selected_project.borrow_mut().take();
                manager.project.set_selected(0);
                manager.updating.set(false);
            }
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.sort.connect_selected_notify(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.clear.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.clear_filters();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.previous_page.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.change_page(-1);
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.next_page.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.change_page(1);
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.saved_view.connect_selected_notify(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.pinned_first.connect_toggled(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.filters_changed();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.pin.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.toggle_pin();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.list.connect_row_selected(move |_, row| {
        if let Some(manager) = weak.upgrade() {
            manager.show_selection(row.map(|row| row.index() as usize));
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.list.connect_row_activated(move |_, _| {
        if let Some(manager) = weak.upgrade() {
            if manager.batch_focus_is_editing() {
                return;
            }
            manager.resume_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.search.connect_activate(move |_| {
        if let Some(manager) = weak.upgrade() {
            let navigation = manager.navigation.borrow().clone();
            if let Some(navigation) = navigation {
                navigation.activate_selected();
            } else {
                manager.resume_selected();
            }
        }
    });
    let search_keys = gtk::EventControllerKey::new();
    search_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&manager);
    search_keys.connect_key_pressed(move |_, key, _, modifiers| {
        let control = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        if modifiers
            .intersects(gtk::gdk::ModifierType::ALT_MASK | gtk::gdk::ModifierType::SUPER_MASK)
            || (control && !matches!(key, gtk::gdk::Key::Home | gtk::gdk::Key::End))
            || (!control && matches!(key, gtk::gdk::Key::Home | gtk::gdk::Key::End))
        {
            return gtk::glib::Propagation::Proceed;
        }
        if weak.upgrade().is_some_and(|manager| {
            let navigation = manager.navigation.borrow().clone();
            navigation.map_or_else(
                || manager.navigate(key),
                |navigation| navigation.navigate(key),
            )
        }) {
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    manager.search.add_controller(search_keys);
    let list_keys = gtk::EventControllerKey::new();
    list_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&manager);
    list_keys.connect_key_pressed(move |_, key, _, modifiers| {
        if !(modifiers - gtk::gdk::ModifierType::LOCK_MASK).is_empty() {
            return gtk::glib::Propagation::Proceed;
        }
        if matches!(key, gtk::gdk::Key::space | gtk::gdk::Key::KP_Space) {
            // GtkListBox binds Space to row activation; here it only toggles
            // the batch checkbox, as the checkbox tooltip promises.
            if weak
                .upgrade()
                .is_some_and(|manager| manager.toggle_focused_batch_check())
            {
                return gtk::glib::Propagation::Stop;
            }
            return gtk::glib::Propagation::Proceed;
        }
        if weak.upgrade().is_some_and(|manager| manager.navigate(key)) {
            gtk::glib::Propagation::Stop
        } else {
            gtk::glib::Propagation::Proceed
        }
    });
    manager.list.add_controller(list_keys);

    let weak = Rc::downgrade(&manager);
    manager.resume.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.resume_selected();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.refresh.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.refresh();
        }
    });
    let weak = Rc::downgrade(&manager);
    manager.copy_command.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.copy_resume_command();
        }
    });
    let window_weak = window.downgrade();
    close.connect_clicked(move |_| {
        if let Some(window) = window_weak.upgrade() {
            window.close();
        }
    });
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = Rc::downgrade(&manager);
    keys.connect_key_pressed(move |_, key, _, _| {
        if matches!(
            key,
            gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::ISO_Enter
        ) {
            if let Some(manager) = weak.upgrade() {
                let confirms_session = manager
                    .window
                    .upgrade()
                    .and_then(|window| gtk::prelude::GtkWindowExt::focus(&window))
                    .is_some_and(|focus| {
                        [
                            manager.search.upcast_ref::<gtk::Widget>(),
                            manager.list.upcast_ref(),
                            manager.resume.upcast_ref(),
                        ]
                        .iter()
                        .any(|target| focus == **target || focus.is_ancestor(*target))
                    });
                if confirms_session && !manager.batch_focus_is_editing() {
                    manager.enter_down.set(true);
                }
            }
        }
        gtk::glib::Propagation::Proceed
    });
    let hint_owner = Rc::downgrade(&manager);
    crate::enter_ownership::install_controller_with_hint(&keys, move || {
        if let Some(manager) = hint_owner.upgrade() {
            manager
                .notice
                .set_text(crate::enter_ownership::RELEASE_HINT);
        }
    });
    let weak = Rc::downgrade(&manager);
    keys.connect_key_released(move |controller, key, _, _| {
        if controller
            .current_event()
            .is_none_or(|event| event.event_type() != gtk::gdk::EventType::KeyRelease)
        {
            return;
        }
        if matches!(
            key,
            gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter | gtk::gdk::Key::ISO_Enter
        ) {
            if let Some(manager) = weak.upgrade() {
                manager.enter_down.set(false);
                // A later, distinct press may confirm a live-session warning.
                if let Some(ack) = manager.conflict_ack.borrow_mut().as_mut() {
                    ack.held = false;
                }
                if manager.completed_activation.get() {
                    manager.close_when_released();
                }
            }
        }
    });

    if !embedded {
        crate::enter_ownership::watch_window(&window);
    }
    let window_weak = window.downgrade();
    let weak = Rc::downgrade(&manager);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK)
            && matches!(key, gtk::gdk::Key::l | gtk::gdk::Key::L)
        {
            if let Some(manager) = weak.upgrade() {
                manager.search.grab_focus();
                manager.search.select_region(0, -1);
            }
            return gtk::glib::Propagation::Stop;
        }
        if key == gtk::gdk::Key::F5 {
            if let Some(manager) = weak.upgrade() {
                manager.refresh();
            }
            return gtk::glib::Propagation::Stop;
        }
        if key == gtk::gdk::Key::Escape {
            if weak
                .upgrade()
                .is_some_and(|manager| manager.escape_keeps_open())
            {
                return gtk::glib::Propagation::Stop;
            }
            if !embedded {
                if let Some(window) = window_weak.upgrade() {
                    window.close();
                }
            }
            gtk::glib::Propagation::Stop
        } else {
            if let Some(manager) = weak.upgrade() {
                manager.escape_armed.set(false);
            }
            gtk::glib::Propagation::Proceed
        }
    });
    if embedded {
        root.add_controller(keys);
    } else {
        window.add_controller(keys);
    }
    #[cfg(test)]
    TEST_MANAGER.with(|slot| *slot.borrow_mut() = Rc::downgrade(&manager));
    manager.render();
    if auto_scan {
        manager.refresh();
    }
    if !embedded {
        window.present();
        manager.search.grab_focus();
    }
    let sidebar = Sidebar {
        root,
        supplemental,
        manager: manager.clone(),
    };
    gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        let Some(window) = manager.window.upgrade() else {
            return gtk::glib::ControlFlow::Break;
        };
        if !manager.embedded && !window.is_visible() {
            return gtk::glib::ControlFlow::Break;
        }
        let library_changed = manager.library.borrow_mut().poll();
        if library_changed {
            manager.render_view(true);
        }
        manager.sync_library_status();
        let ready_changed = manager.preflight.borrow_mut().poll();
        if ready_changed {
            manager.refresh_selection();
        }
        manager.poll_confirmation();
        manager.poll_activation();
        let catalog = manager.scanner.borrow_mut().poll();
        if let Some(catalog) = catalog {
            manager.accept_catalog(catalog);
        }
        // Bound sessions still supply desktop reveal entries while minimized.
        // Pending launches and confirmations also keep quiet discovery active.
        if auto_scan
            && (crate::workspace_visibility::window_is_presented(&window)
                || !manager.existing.borrow().is_empty()
                || manager.activation.borrow().is_some()
                || manager.confirmation.borrow().is_some())
        {
            manager.refresh_in_background();
        }
        gtk::glib::ControlFlow::Continue
    });
    sidebar
}

#[cfg(test)]
mod native_tests {
    use super::*;
    use jterm_core::agent_sessions::{LiveSessionProcess, SessionProvider};

    #[test]
    fn sidebar_live_observations_keep_provider_and_native_id_together() {
        let mut catalog = SessionCatalog::default();
        for pid in [11, 12] {
            catalog.live_processes.push(LiveSessionProcess {
                provider: SessionProvider::Codex,
                id: "shared-id".into(),
                pid,
            });
        }
        let live = live_session_keys(&catalog);
        assert_eq!(live.len(), 1);
        assert!(live.contains(&(SessionProvider::Codex, "shared-id")));
        assert!(!live.contains(&(SessionProvider::Claude, "shared-id")));
        assert!(!live.contains(&(SessionProvider::Codex, "other-id")));
        let unselected = std::iter::from_fn(|| panic!("an empty selection must not scan sources"));
        assert_eq!(selection_position(unselected, None, None), None);
    }

    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn embedded_details_receipts_follow_the_request_across_selections() {
        gtk::init().expect("GTK display");
        let root = std::env::temp_dir().join(format!(
            "workspace-details-{}",
            gtk::glib::uuid_string_random()
        ));
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
        std::fs::create_dir_all(root.join(".codex/sessions")).unwrap();
        let parent = gtk::Window::new();
        let library = Rc::new(RefCell::new(SessionLibraryStore::with_path(
            root.join("library.json"),
        )));
        let sidebar = build(
            &parent,
            Some(root.clone()),
            library,
            HashSet::new(),
            |_| panic!("editing must not launch a session"),
            false,
            true,
        );
        let manager = &sidebar.manager;
        manager
            .shared
            .borrow_mut()
            .isolated_state(&root.join("offline"));
        let mut catalog = SessionCatalog::default();
        for n in 1..=2 {
            catalog.sessions.push(AgentSession {
                provider: SessionProvider::Codex,
                id: format!("01912345-1234-7123-8123-123456789ab{n}"),
                title: format!("Session {n}"),
                cwd: root.clone(),
                updated_at_ms: n,
                status: SessionStatus::Idle,
                preview: String::new(),
                branch: None,
                source: root.join(format!(".codex/sessions/rollout-{n}.jsonl")),
                archived: false,
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.library.borrow().is_loaded() {
            manager.library.borrow_mut().poll();
            assert!(Instant::now() < deadline, "library load timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        manager.accept_catalog(catalog);
        manager.show_selection(Some(0));
        manager.alias.set_text("First edit");
        assert!(
            manager.save_details.is_sensitive(),
            "{}",
            manager.organization_notice.text()
        );
        manager.save_organization();
        let first = *manager.workspace_saves.borrow().keys().next().unwrap();
        assert!(!manager.alias.is_sensitive());
        assert!(!manager.revert_details.is_sensitive());
        manager.finish_workspace_save(first + 100, Ok(()));
        assert!(
            manager.organization_is_saving(),
            "unrelated pin acknowledgement"
        );

        manager.show_selection(Some(1));
        manager.alias.set_text("Second edit");
        manager.tags.set_text("pending");
        assert!(manager.save_details.is_sensitive());
        manager.save_organization();
        assert_eq!(manager.workspace_saves.borrow().len(), 2);
        // Deliver A's acknowledgement before B's real offline-host failure.
        manager.finish_workspace_save(first, Ok(()));
        assert!(manager.organization_is_saving());
        assert!(manager.organization_dirty.get());
        assert_eq!(manager.alias.text().as_str(), "Second edit");
        manager.show_selection(Some(0));
        assert!(!manager.organization_dirty.get());
        manager.alias.set_text("Later draft");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !manager.workspace_saves.borrow().is_empty() {
            sidebar.cli_rows();
            assert!(Instant::now() < deadline, "workspace reply timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(manager.organization_dirty.get());
        assert!(manager.organization_error.borrow().is_none());
        assert_eq!(manager.alias.text().as_str(), "Later draft");
        manager.show_selection(Some(1));
        assert!(manager.organization_error.borrow().is_some());
        assert_eq!(manager.alias.text().as_str(), "Second edit");
        assert_eq!(manager.tags.text().as_str(), "pending");
        assert!(manager.save_details.is_sensitive());
        manager.save_organization();
        manager.show_selection(Some(0));
        manager.show_selection(Some(1));
        assert!(manager.organization_is_saving());
        assert!(manager.organization_error.borrow().is_none());
        assert_eq!(manager.alias.text().as_str(), "Second edit");
        parent.destroy();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn embedded_workspace_navigation_focuses_exact_session_without_closing_window() {
        gtk::init().expect("GTK display");
        let directory = std::env::temp_dir().join(format!(
            "workspace-sidebar-{}",
            gtk::glib::uuid_string_random()
        ));
        std::fs::create_dir_all(directory.join(".codex/sessions/2026/11/01")).unwrap();
        let library = Rc::new(RefCell::new(SessionLibraryStore::with_path(
            directory.join("library.json"),
        )));
        let session = AgentSession {
            provider: SessionProvider::Codex,
            id: "01912345-1234-7123-8123-123456789abc".into(),
            title: "Actual session identity".into(),
            cwd: directory.clone(),
            updated_at_ms: 1,
            status: SessionStatus::Idle,
            preview: "A native sidebar integration test".into(),
            branch: None,
            source: directory.join(".codex/sessions/2026/11/01/rollout.jsonl"),
            archived: false,
        };
        let key = runtime_identity(&session);
        let activated = Rc::new(RefCell::new(Vec::new()));
        let captured = activated.clone();
        let parent = gtk::Window::new();
        parent.set_default_size(600, 600);
        let sidebar = Rc::new(build(
            &parent,
            Some(directory.clone()),
            library,
            [key.clone()].into_iter().collect(),
            move |request| {
                assert!(
                    request.launch.is_none(),
                    "an existing runtime is only focused"
                );
                captured.borrow_mut().push(request.runtime_key);
                request.completion.send(Ok(())).unwrap();
            },
            false,
            true,
        ));
        let weak = Rc::downgrade(&sidebar);
        let navigation = super::super::workspace_navigation::Navigation::new(move |action| {
            if let super::super::workspace_navigation::Action::Cli(id) = action {
                if let Some(sidebar) = weak.upgrade() {
                    sidebar.activate(&id);
                }
            }
        });
        sidebar.bind_navigation(&navigation);
        sidebar.supplemental.append(&navigation.root);
        let mut catalog = SessionCatalog::default();
        catalog.sessions.push(session);
        sidebar.manager.accept_catalog(catalog);
        sidebar
            .manager
            .shared
            .borrow_mut()
            .isolated_state(&directory.join("test-host"));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            sidebar.manager.library.borrow_mut().poll();
            let rows = sidebar.cli_rows();
            if !rows.is_empty() {
                navigation.sync(rows, &sidebar.filter());
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background source projection timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        parent.set_child(Some(&sidebar.root));
        parent.present();
        let context = gtk::glib::MainContext::default();
        for _ in 0..30 {
            while context.pending() {
                context.iteration(false);
            }
        }
        sidebar.manager.kind_scope.set_selected(2);
        navigation.sync(sidebar.cli_rows(), &sidebar.filter());
        assert_eq!(sidebar.filter().kind, ConversationScope::Api);
        assert!(!navigation.navigate(gtk::gdk::Key::Down));
        assert!(activated.borrow().is_empty());

        sidebar.manager.archive_view.set_selected(1);
        sidebar.manager.saved_view.set_selected(1);
        sidebar.manager.set_quick_view(SessionQuickView::NeedsInput);
        let filtered = sidebar.filter();
        assert!(filtered.needs_attention && filtered.pinned);
        assert_eq!(filtered.archive, 1);
        assert_eq!(filtered.kind, ConversationScope::Api);

        sidebar.manager.search.set_text("renderer");
        sidebar.manager.project_only.set_active(true);
        sidebar.manager.provider.set_selected(2);
        let previous = sidebar.filter();
        sidebar.show_codex_sessions();
        sidebar.show_codex_sessions();
        let codex = sidebar.filter();
        assert_eq!(codex.kind, ConversationScope::Cli);
        assert_eq!(codex.provider.as_deref(), Some("Codex"));
        assert_eq!(codex.query, "renderer");
        assert_eq!(codex.project.as_ref(), Some(&directory));
        assert!(codex.needs_attention && codex.pinned);
        assert_eq!(codex.archive, 1);
        sidebar.manager.codex_scope.emit_clicked();
        assert!(sidebar.filter() == previous);
        sidebar.manager.codex_scope.emit_clicked();
        sidebar.manager.provider.set_selected(2);
        assert!(!sidebar.manager.codex_scope.is_active());
        assert_eq!(sidebar.filter().provider.as_deref(), Some("Claude"));
        assert!(activated.borrow().is_empty());

        sidebar.show_codex_sessions();
        sidebar.manager.clear_filters();
        assert!(!sidebar.manager.codex_scope.is_active());
        assert!(sidebar.filter().provider.is_none());
        navigation.sync(sidebar.cli_rows(), &sidebar.filter());
        assert_eq!(sidebar.filter().kind, ConversationScope::All);
        assert!(navigation.navigate(gtk::gdk::Key::Down));
        assert!(
            activated.borrow().is_empty(),
            "keyboard browsing cannot launch or focus a session"
        );
        navigation.activate_selected();
        sidebar.manager.poll_activation();
        while context.pending() {
            context.iteration(false);
        }
        assert_eq!(*activated.borrow(), vec![key]);
        assert!(
            parent.is_visible(),
            "activation must not close the main workspace"
        );
        assert_eq!(
            sidebar.root.root(),
            Some(parent.clone().upcast::<gtk::Root>())
        );
        assert!(
            !sidebar.manager.completed_activation.get(),
            "the persistent sidebar accepts the next activation"
        );
        // A catalog refresh can move the selected row to a different
        // page. Other homes and an unresolved source have the same UUID.
        let manager = &sidebar.manager;
        let selected = manager.selected_session().unwrap();
        let other_home = directory.join("other/sessions");
        std::fs::create_dir_all(&other_home).unwrap();
        let mut others = SessionCatalog::default();
        for index in 0..=PAGE_SIZE {
            let mut item = selected.clone();
            item.source = other_home.join(format!("rollout-{index}.jsonl"));
            if index == 0 {
                item.source = directory.join("missing/sessions/unresolved.jsonl");
            } else if index > 1 {
                item.id = format!("01912345-1234-7123-8123-{index:012x}");
            }
            others.sessions.push(item);
        }
        let mut all = others.clone();
        all.sessions.push(selected.clone());
        manager.accept_catalog(all.clone());
        assert_eq!(manager.page.get(), 1);
        assert_eq!(manager.selected_session().as_ref(), Some(&selected));
        manager.accept_catalog(others);
        assert!(manager.selected_session().is_none());
        assert!(manager.list.selected_row().is_none());
        manager.accept_catalog(all);
        assert_eq!(manager.selected_session().as_ref(), Some(&selected));
        // The raw catalog and UUID stay identical while the profile moves.
        // Never carry the old selection, draft or Resume action into that home.
        let profile = directory.join("profile");
        std::os::unix::fs::symlink(directory.join(".codex"), &profile).unwrap();
        let mut linked = selected.clone();
        linked.source = profile.join("sessions/2026/11/01/rollout.jsonl");
        let original = identity(&selected);
        assert_eq!(identity(&linked), original);
        let mut unchanged = SessionCatalog::default();
        unchanged.sessions.push(linked.clone());
        manager.accept_catalog(unchanged.clone());
        let row = manager.list.selected_row().unwrap();
        manager
            .alias
            .set_text("Unfinished name for original source");
        manager.accept_catalog(unchanged.clone());
        assert_eq!(manager.list.selected_row().as_ref(), Some(&row));
        assert!(manager.organization_dirty.get());

        std::fs::remove_file(&profile).unwrap();
        std::os::unix::fs::symlink(directory.join("other"), &profile).unwrap();
        assert_ne!(identity(&linked), original);
        for _ in 0..2 {
            manager.accept_catalog(unchanged.clone());
            assert!(manager.list.selected_row().is_none());
            assert!(manager.selected_session().is_none());
            assert_eq!(manager.hidden_selection.borrow().as_ref(), Some(&original));
            assert!(manager.organization_key.borrow().is_none());
            assert!(manager.alias.text().is_empty());
            assert!(!manager.resume.is_sensitive());
            manager.resume_selected();
            assert!(manager.confirmation.borrow().is_none());
        }

        std::fs::remove_file(&profile).unwrap();
        std::os::unix::fs::symlink(directory.join(".codex"), &profile).unwrap();
        manager.accept_catalog(unchanged);
        assert_eq!(manager.list.selected_row().as_ref(), Some(&row));
        assert_eq!(manager.selected_session().as_ref(), Some(&linked));
        assert_eq!(
            manager.alias.text().as_str(),
            "Unfinished name for original source"
        );
        assert!(manager.organization_dirty.get());
        assert_eq!(activated.borrow().len(), 1, "refresh cannot activate a row");
        parent.destroy();
        sidebar.manager.navigation.borrow_mut().take();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// Run in an isolated Xvfb session; verifies real GTK signals and exact
    /// launch argv without starting a provider or reading personal history.
    #[test]
    #[ignore = "requires a native GTK display; run under Xvfb"]
    fn session_manager_filters_preserves_selection_and_resumes_exact_argv() {
        gtk::init().expect("GTK display");
        let directory = std::env::temp_dir().join(format!(
            "agent-manager-gtk-{}",
            gtk::glib::uuid_string_random()
        ));
        std::fs::create_dir(&directory).unwrap();
        let source = directory.join("session.jsonl");
        std::fs::write(&source, "{}\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let library = Rc::new(RefCell::new(SessionLibraryStore::with_path(
            directory.join("library.json"),
        )));
        let received = Rc::new(RefCell::new(None));
        let captured = received.clone();
        let opened_title = Rc::new(RefCell::new(None));
        let captured_title = opened_title.clone();
        let parent = gtk::Window::new();
        show_inner(
            &parent,
            Some(directory.clone()),
            library.clone(),
            HashSet::new(),
            move |request| {
                *captured.borrow_mut() = request.launch.clone();
                *captured_title.borrow_mut() = Some(request.title.clone());
                let _ = request.completion.send(Ok(()));
            },
            false,
        );
        let manager = TEST_MANAGER.with(|slot| slot.borrow().upgrade()).unwrap();
        let session = |provider, id: &str, title: &str, status| AgentSession {
            provider,
            id: id.into(),
            title: title.into(),
            cwd: directory.clone(),
            updated_at_ms: 0,
            status,
            preview: "Repair renderer and preserve input".into(),
            branch: Some("feature/renderer".into()),
            source: source.clone(),
            archived: false,
        };
        manager.catalog.borrow_mut().sessions = vec![
            session(
                SessionProvider::Codex,
                "01912345-1234-7123-8123-123456789abc",
                "Renderer regression",
                SessionStatus::Waiting,
            ),
            session(
                SessionProvider::Claude,
                "01912345-1234-7123-8123-123456789abd",
                "Editor diagnostics",
                SessionStatus::Idle,
            ),
        ];
        manager.catalog.borrow_mut().live_processes = vec![LiveSessionProcess {
            provider: SessionProvider::Codex,
            id: "01912345-1234-7123-8123-123456789abc".into(),
            pid: 42,
        }];
        *manager.search_index.borrow_mut() = SessionSearchIndex::new(&manager.catalog.borrow());
        manager.render();
        assert_eq!(manager.visible.borrow().len(), 2);
        if let Some(path) = std::env::var_os("JTERM_AGENT_SESSIONS_SCREENSHOT") {
            let context = gtk::glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_millis(300);
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(std::process::Command::new("import")
                .args(["-window", "root"])
                .arg(path)
                .status()
                .unwrap()
                .success());
        }

        assert!(manager.overview.text().contains("1 last needed input"));
        let wait_library = |library: &Rc<RefCell<SessionLibraryStore>>| {
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end {
                library.borrow_mut().poll();
                if library.borrow().is_loaded() && !library.borrow().is_busy() {
                    library.borrow_mut().poll();
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(
                library.borrow().error().is_none(),
                "{:?}",
                library.borrow().error()
            );
        };
        wait_library(&library);
        manager.show_selection(Some(0));
        let settle_events = || {
            let context = gtk::glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_millis(350);
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let first = manager.visible.borrow()[0].clone();
        let second = manager.visible.borrow()[1].clone();
        manager
            .existing
            .borrow_mut()
            .extend([runtime_identity(&first), runtime_identity(&second)]);
        manager.show_selection(Some(0));
        // GtkButton's keyboard action waits 250 ms before clicked. Begin all
        // eligible actions for A, then move to B before that timeout expires.
        for button in [
            &manager.archive,
            manager.pin.upcast_ref::<gtk::Button>(),
            &manager.resume,
        ] {
            assert!(button.is_sensitive() && button.is_realized());
            button.emit_by_name::<()>("activate", &[]);
        }
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        settle_events();
        assert!(
            opened_title.borrow().is_none(),
            "a delayed resume cannot switch B"
        );
        for session in [&first, &second] {
            assert!(!library
                .borrow()
                .snapshot()
                .is_archived(session.provider, &session.id));
            assert!(!library
                .borrow()
                .snapshot()
                .is_pinned(session.provider, &session.id));
        }
        manager.existing.borrow_mut().clear();
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        settle_events();
        let controllers = manager.archive.observe_controllers();
        let click = (0..controllers.n_items())
            .find_map(|index| controllers.item(index).and_downcast::<gtk::GestureClick>())
            .expect("GtkButton click gesture");
        assert!(manager.archive.contains(8.0, 8.0));
        click.emit_by_name::<()>("pressed", &[&1_i32, &8.0_f64, &8.0_f64]);
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        settle_events();
        assert!(manager.archive.contains(8.0, 8.0));
        click.emit_by_name::<()>("released", &[&1_i32, &8.0_f64, &8.0_f64]);
        settle_events();
        assert!(
            !library
                .borrow()
                .snapshot()
                .is_archived(second.provider, &second.id),
            "a pointer press for A cannot archive B on release"
        );
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        let organized = manager.selected_session().unwrap();
        manager.alias.set_text("Renderer command center");
        manager.tags.set_text("review, frontend");
        assert!(manager.organization_dirty.get());
        assert!(!manager.archive.is_sensitive());
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        assert!(!manager.organization_dirty.get());
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        assert_eq!(manager.alias.text().as_str(), "Renderer command center");
        assert_eq!(manager.tags.text().as_str(), "review, frontend");
        assert!(
            manager.organization_dirty.get(),
            "row navigation retains identity-keyed drafts"
        );
        manager.search.set_text("no such session");
        assert!(manager.visible.borrow().is_empty());
        manager.clear_filters();
        assert_eq!(manager.alias.text().as_str(), "Renderer command center");
        assert!(
            manager.organization_dirty.get(),
            "filters retain a hidden session's draft"
        );
        let mut refreshed = manager.catalog.borrow().clone();
        refreshed.sessions[0]
            .preview
            .push_str(" · new saved activity");
        manager.accept_catalog(refreshed);
        assert_eq!(manager.alias.text().as_str(), "Renderer command center");
        assert_eq!(manager.tags.text().as_str(), "review, frontend");
        assert!(
            manager.organization_dirty.get(),
            "background scans preserve drafts"
        );
        assert!(library
            .borrow()
            .snapshot()
            .alias(organized.provider, &organized.id)
            .is_none());
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        manager.alias.set_text("Keep this unsaved draft");
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        for button in [&manager.save_details, &manager.revert_details] {
            assert!(button.is_sensitive() && button.is_realized());
            button.emit_by_name::<()>("activate", &[]);
        }
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        settle_events();
        assert!(
            manager.organization_dirty.get(),
            "a delayed revert must not discard B"
        );
        assert_eq!(manager.alias.text().as_str(), "Keep this unsaved draft");
        assert!(
            library
                .borrow()
                .snapshot()
                .alias(second.provider, &second.id)
                .is_none(),
            "a delayed save must not write B"
        );
        manager.revert_organization();
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        manager.save_organization();
        assert_eq!(
            manager.organization_saving.borrow().as_deref(),
            Some(identity(&organized).as_str())
        );
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        let other = manager.selected_session().unwrap();
        manager.alias.set_text("Other session draft");
        manager.tags.set_text("backend, held");
        wait_library(&library);
        manager.render_view(true);
        assert_eq!(manager.selected_session().unwrap().id, other.id);
        assert!(
            manager.organization_dirty.get(),
            "completion for A must not clear draft B"
        );
        assert_eq!(manager.alias.text().as_str(), "Other session draft");
        assert_eq!(manager.tags.text().as_str(), "backend, held");
        assert!(library
            .borrow()
            .snapshot()
            .alias(other.provider, &other.id)
            .is_none());
        manager.revert_organization();
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        assert!(!manager.organization_dirty.get());
        assert_eq!(
            library
                .borrow()
                .snapshot()
                .alias(organized.provider, &organized.id),
            Some("Renderer command center")
        );
        assert_eq!(
            library
                .borrow()
                .snapshot()
                .tags(organized.provider, &organized.id),
            &["frontend", "review"]
        );
        manager.alias.set_text("Temporary name");
        manager.alias.set_text("Renderer command center");
        manager.save_organization();
        assert!(manager.organization_saving.borrow().is_some());
        wait_library(&library);
        manager.update_library_status();
        assert!(
            manager.organization_saving.borrow().is_none(),
            "an unchanged snapshot still acknowledges the save"
        );
        assert!(!manager.organization_dirty.get());
        assert!(manager.alias.is_sensitive());
        manager.search.set_text("tag:review provider:codex");
        assert_eq!(manager.visible.borrow().len(), 1);
        assert_eq!(manager.selected_session().unwrap().id, organized.id);
        manager.clear_filters();
        // 54 characters fit the field but exceed the 160-byte name limit.
        let oversized = "名".repeat(54);
        manager.alias.set_text(&oversized);
        assert_eq!(manager.alias.text().as_str(), oversized);
        let expected =
            validate_session_details(&oversized, manager.tags.text().as_str()).unwrap_err();
        assert!(
            !manager.save_details.is_sensitive(),
            "an invalid draft is explained before Save"
        );
        assert_eq!(manager.organization_notice.text().as_str(), expected);
        manager.save_organization();
        assert!(manager.organization_saving.borrow().is_none());
        manager.update_library_status();
        assert_eq!(manager.organization_notice.text().as_str(), expected);
        manager.revert_organization();
        assert_eq!(manager.alias.text().as_str(), "Renderer command center");
        manager.archive_selected();
        wait_library(&library);
        manager.render_view(true);
        assert!(library
            .borrow()
            .snapshot()
            .is_archived(organized.provider, &organized.id));
        assert_eq!(manager.visible.borrow().len(), 1);
        assert!(manager
            .visible
            .borrow()
            .iter()
            .all(|session| session.id != organized.id));
        manager.set_quick_view(SessionQuickView::Archived);
        assert_eq!(manager.visible.borrow().len(), 1);
        assert_eq!(manager.selected_session().unwrap().id, organized.id);
        assert_eq!(
            manager.archive.label().as_deref(),
            Some("Restore to active")
        );
        manager.archive_selected();
        wait_library(&library);
        manager.render_view(true);
        assert!(manager.visible.borrow().is_empty());
        manager.set_quick_view(SessionQuickView::All);
        assert_eq!(manager.visible.borrow().len(), 2);
        assert!(
            received.borrow().is_none(),
            "organization and view changes never launch a provider"
        );
        assert!(
            opened_title.borrow().is_none(),
            "organization does not even request a tab switch"
        );
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "{}\n");
        assert!(library
            .borrow()
            .snapshot()
            .last_resumed(organized.provider, &organized.id)
            .is_none());
        manager.set_quick_view(SessionQuickView::NeedsInput);
        assert_eq!(manager.selected_session().unwrap().id, organized.id);
        assert_eq!(manager.visible.borrow().len(), 1);
        manager.set_quick_view(SessionQuickView::Live);
        assert_eq!(manager.visible.borrow().len(), 1);
        manager.clear_filters();
        manager.show_selection(Some(0));
        let pinned = manager.selected_session().unwrap();
        let pinned_row = manager.list.row_at_index(0).unwrap();
        manager.pin.set_active(true);
        manager.toggle_pin();
        wait_library(&library);
        manager.render_view(true);
        assert!(library
            .borrow()
            .snapshot()
            .is_pinned(pinned.provider, &pinned.id));
        assert_eq!(
            manager.list.row_at_index(0).unwrap(),
            pinned_row,
            "pin marker updates reuse the GTK row"
        );
        assert!(manager.rows.borrow()[0].title.text().starts_with('★'));
        assert!(
            received.borrow().is_none(),
            "pinning never launches a session"
        );
        let restarted = Rc::new(RefCell::new(SessionLibraryStore::with_path(
            directory.join("library.json"),
        )));
        wait_library(&restarted);
        assert!(
            restarted
                .borrow()
                .snapshot()
                .is_pinned(pinned.provider, &pinned.id),
            "pins survive a fresh store instance"
        );
        manager.saved_view.set_selected(1);
        assert_eq!(manager.matched.borrow().len(), 1);
        manager.pin.set_active(false);
        manager.toggle_pin();
        wait_library(&library);
        manager.render_view(true);
        assert!(
            manager.visible.borrow().is_empty(),
            "unpinning respects the pinned-only filter"
        );
        assert!(received.borrow().is_none());
        manager.clear_filters();
        let resumed = manager.catalog.borrow().sessions[1].clone();
        // The host alone records a completed activation; opening/filtering the
        // manager and both pin mutations have left all resume timestamps empty.
        assert!(library
            .borrow()
            .snapshot()
            .last_resumed(pinned.provider, &pinned.id)
            .is_none());
        library
            .borrow_mut()
            .record_resumed(resumed.provider, &resumed.id)
            .unwrap();
        wait_library(&library);
        manager.render_view(true);
        manager.saved_view.set_selected(2);
        assert_eq!(manager.visible.borrow().len(), 1);
        assert_eq!(manager.selected_session().unwrap().id, resumed.id);
        manager.sort.set_selected(3);
        assert!(manager.rows.borrow()[0].meta.text().contains("Resumed"));
        manager.clear_filters();

        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        let selected = manager.selected.borrow().clone();
        manager.render();
        assert_eq!(
            *manager.selected.borrow(),
            selected,
            "refresh retains stable provider/session identity"
        );
        // An unchanged background scan must preserve actual GTK objects,
        // selection and the scroller, rather than only reselecting by index.
        let original = manager.catalog.borrow().clone();
        let row_before = manager.list.row_at_index(1).unwrap();
        let old_scroll = manager.list_scroll.vadjustment().value();
        manager.accept_catalog(original.clone());
        assert_eq!(manager.list.row_at_index(1).unwrap(), row_before);
        assert_eq!(manager.list_scroll.vadjustment().value(), old_scroll);
        assert_eq!(*manager.selected.borrow(), selected);

        let sibling = directory.with_extension("outside");
        let nested = directory.join("nested-project");
        std::fs::create_dir(&sibling).unwrap();
        std::fs::create_dir(&nested).unwrap();
        let mut large = original.clone();
        large.sessions = (0..2048)
            .map(|i| {
                let mut item = session(
                    SessionProvider::Codex,
                    &format!("01912345-1234-7123-8123-{i:012x}"),
                    &format!("Renderer task {i:04}"),
                    SessionStatus::Idle,
                );
                item.cwd = if i % 2 == 0 {
                    nested.clone()
                } else {
                    sibling.clone()
                };
                item.updated_at_ms = i;
                item
            })
            .collect();
        large.live_processes.clear();
        manager.accept_catalog(large.clone());
        assert_eq!(manager.matched.borrow().len(), 2048);
        assert_eq!(manager.visible.borrow().len(), PAGE_SIZE);
        assert_eq!(manager.rows.borrow().len(), PAGE_SIZE);
        assert!(manager.page_label.text().contains("of 2048"));
        assert!(manager.next_page.is_sensitive());
        assert!(manager.navigate(gtk::gdk::Key::End));
        assert_eq!(manager.page.get(), 25);
        assert_eq!(manager.visible.borrow().len(), 48);
        let last = manager.selected.borrow().clone();
        let page_last_row = manager.list.row_at_index(0).unwrap();
        manager.accept_catalog(large.clone());
        assert_eq!(manager.page.get(), 25);
        assert_eq!(*manager.selected.borrow(), last);
        assert_eq!(manager.list.row_at_index(0).unwrap(), page_last_row);
        manager.navigate(gtk::gdk::Key::Home);
        assert_eq!(manager.page.get(), 0);
        manager.project_only.set_active(true);
        assert_eq!(manager.matched.borrow().len(), 1024);
        assert!(manager
            .visible
            .borrow()
            .iter()
            .all(|item| item.cwd.starts_with(&directory)));
        manager.clear_filters();
        assert_eq!(manager.matched.borrow().len(), 2048);
        assert!(!manager.project_only.is_active());
        let project_index = manager
            .project_paths
            .borrow()
            .iter()
            .position(|path| path == &nested)
            .unwrap();
        manager.project.set_selected(project_index as u32 + 1);
        assert_eq!(manager.matched.borrow().len(), 1024);
        assert_eq!(manager.selected_project.borrow().as_ref(), Some(&nested));
        assert!(manager
            .visible
            .borrow()
            .iter()
            .all(|session| session.cwd == nested));
        manager.accept_catalog(large.clone());
        assert_eq!(manager.selected_project.borrow().as_ref(), Some(&nested));
        manager.clear_filters();
        assert!(manager.selected_project.borrow().is_none());
        assert_eq!(manager.matched.borrow().len(), 2048);
        // A fresh ranking must choose the first result, even when the old
        // selection also matches the new query through an incidental preview.
        large.sessions[0].preview = "critical cache repair".into();
        large.sessions[1].title = "critical cache repair".into();
        large.live_processes = vec![LiveSessionProcess {
            provider: SessionProvider::Codex,
            id: large.sessions[0].id.clone(),
            pid: 77,
        }];
        manager.accept_catalog(large.clone());
        manager.search.set_text(&large.sessions[0].id);
        assert_eq!(
            *manager.selected.borrow(),
            Some(identity(&large.sessions[0]))
        );
        manager.search.set_text("critical cache repair");
        assert_eq!(
            *manager.selected.borrow(),
            Some(identity(&large.sessions[1]))
        );
        manager.clear_filters();
        manager.sort.set_selected(2);
        assert_eq!(
            *manager.selected.borrow(),
            Some(identity(&large.sessions[0]))
        );
        manager.clear_filters();
        manager.accept_catalog(original);
        std::fs::remove_dir(&nested).unwrap();
        std::fs::remove_dir(&sibling).unwrap();

        manager.provider.set_selected(1);
        assert_eq!(manager.visible.borrow().len(), 1);
        manager.status.set_selected(2);
        assert_eq!(manager.visible.borrow().len(), 1);
        manager.search.set_text("not-present");
        assert!(manager.visible.borrow().is_empty());
        assert!(!manager.resume.is_sensitive());
        manager.search.set_text("renderer");
        let wait_ready = |manager: &Manager| {
            let end = Instant::now() + Duration::from_secs(5);
            while Instant::now() < end {
                manager.preflight.borrow_mut().poll();
                if !manager.preflight.borrow().is_busy() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            manager.show_selection(manager.list.selected_row().map(|row| row.index() as usize));
        };
        wait_ready(&manager);
        std::fs::remove_file(&source).unwrap();
        // The fixture observed this conversation's CLI (PID 42): the first
        // Resume only explains that another CLI would share its history.
        manager.resume_selected();
        assert!(
            manager
                .notice
                .text()
                .contains("already running this conversation (PID 42)"),
            "{}",
            manager.notice.text()
        );
        assert!(manager.confirmation.borrow().is_none());
        assert_eq!(manager.resume.label().as_deref(), Some("Resume anyway"));
        assert!(received.borrow().is_none());
        // Reading the warning takes longer than a double-click.
        if let Some(ack) = manager.conflict_ack.borrow_mut().as_mut() {
            ack.armed_at = Instant::now()
                .checked_sub(SESSION_RESUME_ANYWAY_DELAY)
                .unwrap_or(ack.armed_at);
        }
        manager.resume_selected();
        wait_ready(&manager);
        manager.poll_confirmation();
        assert!(
            received.borrow().is_none(),
            "stale history cannot launch from a displayed snapshot"
        );
        assert!(manager.notice.text().contains("no longer exists"));
        std::fs::write(&source, "{}\n").unwrap();
        // An already open tab remains switchable independently of launch
        // readiness; the host acknowledges it without a new process plan.
        manager.confirmation.borrow_mut().take();
        let target = manager.selected_session().unwrap();
        manager
            .existing
            .borrow_mut()
            .insert(runtime_identity(&target));
        manager.search.emit_activate();
        manager.poll_activation();
        assert!(
            received.borrow().is_none(),
            "existing focus never requests a process launch"
        );
        // Prepared launch correctness is covered by native host smoke; this
        // component test also validates generic provider/session identity.
        assert_eq!(target.provider, SessionProvider::Codex);
        assert_eq!(target.id, "01912345-1234-7123-8123-123456789abc");
        assert_eq!(
            opened_title.borrow().as_deref(),
            Some("Codex · Renderer command center")
        );
        parent.close();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// Run in an isolated Xvfb session. A background refresh that hides the
    /// inspected conversation must not select another one, a live CLI needs
    /// a second, deliberate Resume for one attempt only, Space only toggles
    /// the batch checkbox, Escape leaves an editor before it can close the
    /// manager, and the user's own archive explains why its row left.
    #[test]
    #[ignore = "requires a native GTK display; run under Xvfb"]
    fn agent_management_v4_refresh_never_retargets_and_guards_live_resume() {
        gtk::init().expect("GTK display");
        let directory = std::env::temp_dir().join(format!(
            "agent-manager-v4-{}",
            gtk::glib::uuid_string_random()
        ));
        std::fs::create_dir(&directory).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let source = directory.join("session.jsonl");
        std::fs::write(&source, "{}\n").unwrap();
        let library = Rc::new(RefCell::new(SessionLibraryStore::with_path(
            directory.join("library.json"),
        )));
        let launched = Rc::new(RefCell::new(Vec::<String>::new()));
        let captured = launched.clone();
        let parent = gtk::Window::new();
        show_inner(
            &parent,
            Some(directory.clone()),
            library.clone(),
            HashSet::new(),
            move |request| {
                captured.borrow_mut().push(request.id.clone());
                let _ = request.completion.send(Ok(()));
            },
            false,
        );
        let manager = TEST_MANAGER.with(|slot| slot.borrow().upgrade()).unwrap();
        let pump = || {
            let context = gtk::glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            library.borrow_mut().poll();
            if library.borrow().is_loaded() && !library.borrow().is_busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let session = |id: &str, title: &str, updated_at_ms| AgentSession {
            provider: SessionProvider::Codex,
            id: id.into(),
            title: title.into(),
            cwd: directory.clone(),
            updated_at_ms,
            status: SessionStatus::Idle,
            preview: String::new(),
            branch: None,
            source: source.clone(),
            archived: false,
        };
        let live = "01912345-1234-7123-8123-000000000001";
        let quiet = "01912345-1234-7123-8123-000000000002";
        let full = SessionCatalog {
            sessions: vec![
                session(live, "Live renderer", 2),
                session(quiet, "Quiet editor", 1),
            ],
            live_processes: vec![LiveSessionProcess {
                provider: SessionProvider::Codex,
                id: live.into(),
                pid: 4242,
            }],
            ..Default::default()
        };
        manager.accept_catalog(full.clone());
        assert!(!manager.list.activates_on_single_click());

        // Inspect the second row, then let a refresh remove it.
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        assert_eq!(manager.selected_session().unwrap().id, quiet);
        let mut without_quiet = full.clone();
        without_quiet.sessions.retain(|session| session.id != quiet);
        manager.accept_catalog(without_quiet);
        assert!(manager.list.selected_row().is_none(), "no substitute row");
        assert!(manager.selected_session().is_none());
        assert!(!manager.resume.is_sensitive());
        assert!(manager
            .detail
            .text()
            .contains("nothing was selected in its place"));
        manager.resume_selected();
        assert!(launched.borrow().is_empty());
        // When the refresh shows it again, the same identity is restored.
        manager.accept_catalog(full.clone());
        assert_eq!(manager.selected_session().unwrap().id, quiet);

        // A conversation already running elsewhere needs a second Resume.
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        assert_eq!(manager.selected_session().unwrap().id, live);
        // The exact command arrives with the background readiness check.
        let expected = full.sessions[0].resume_launch().unwrap().display_command();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && !manager.detail.text().contains(&expected) {
            pump();
        }
        assert!(manager.detail.text().contains(&expected));
        assert!(manager.copy_command.is_sensitive());
        manager.copy_resume_command();
        assert_eq!(manager.notice.text().as_str(), "Copied the resume command.");
        manager.resume_selected();
        assert!(manager.notice.text().contains("PID 4242"));
        assert_eq!(manager.resume.label().as_deref(), Some("Resume anyway"));
        assert!(manager.confirmation.borrow().is_none());
        // Selecting another conversation forgets the acknowledgement.
        manager
            .list
            .select_row(manager.list.row_at_index(1).as_ref());
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        assert_eq!(manager.resume.label().as_deref(), Some("Resume in New Tab"));
        manager.resume_selected();
        assert!(
            manager.confirmation.borrow().is_none(),
            "warning shown again"
        );
        // Escape cancels the pending warning without closing the manager.
        assert!(manager.escape_keeps_open());
        assert_eq!(manager.notice.text().as_str(), "Resume cancelled.");
        assert!(manager.conflict_ack.borrow().is_none());
        let read_warning = || {
            if let Some(ack) = manager.conflict_ack.borrow_mut().as_mut() {
                ack.armed_at = Instant::now()
                    .checked_sub(SESSION_RESUME_ANYWAY_DELAY)
                    .unwrap_or(ack.armed_at);
            }
        };
        manager.resume_selected();
        // The second click of a double-click cannot confirm it unread.
        manager.resume_selected();
        assert!(manager.confirmation.borrow().is_none(), "too soon");
        read_warning();
        manager.resume_selected();
        assert_eq!(
            manager.confirmation.borrow().as_ref(),
            manager
                .selected_session()
                .as_ref()
                .map(runtime_identity)
                .as_ref(),
            "the explicit second Resume proceeds to the launch check"
        );
        // Escape also cancels a confirmed launch that is still being checked.
        assert!(manager.escape_keeps_open());
        assert!(manager.confirmation.borrow().is_none());
        assert_eq!(manager.notice.text().as_str(), "Resume cancelled.");
        // A confirmation covers one attempt: when its launch check fails,
        // the next Resume warns again.
        manager.resume_selected();
        read_warning();
        std::fs::remove_file(&source).unwrap();
        manager.resume_selected();
        assert!(manager.confirmation.borrow().is_some());
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && manager.confirmation.borrow().is_some() {
            pump();
        }
        assert!(manager.confirmation.borrow().is_none());
        assert!(manager.conflict_ack.borrow().is_none(), "attempt abandoned");
        assert!(manager.notice.text().contains("no longer exists"));
        assert!(launched.borrow().is_empty());
        std::fs::write(&source, "{}\n").unwrap();
        manager.resume_selected();
        assert!(manager.notice.text().contains("PID 4242"), "warns again");
        assert!(manager.confirmation.borrow().is_none());

        // Space toggles the focused row's batch checkbox instead of resuming.
        manager.show_selection(Some(0));
        let checked = manager.rows.borrow()[0].checked.is_active();
        assert!(manager.toggle_focused_batch_check());
        assert_ne!(manager.rows.borrow()[0].checked.is_active(), checked);
        assert!(launched.borrow().is_empty());

        // Escape inside an editor surrenders focus to search first.
        manager.conflict_ack.borrow_mut().take();
        pump();
        let window = manager.window.upgrade().unwrap();
        assert!(manager.alias.is_sensitive());
        assert!(manager.alias.grab_focus(), "alias focus");
        pump();
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        assert!(
            focus
                .as_ref()
                .is_some_and(|focus| focus.is_ancestor(&manager.alias)
                    || *focus == *manager.alias.upcast_ref::<gtk::Widget>()),
            "focus is {focus:?}"
        );
        assert!(manager.escape_keeps_open());
        pump();
        let focus = gtk::prelude::GtkWindowExt::focus(&window);
        assert!(
            focus
                .as_ref()
                .is_some_and(|focus| focus.is_ancestor(&manager.search)),
            "focus is {focus:?}"
        );
        assert!(manager.window.upgrade().is_some(), "manager stays open");
        // With unsaved drafts the first Escape warns; the next one closes.
        manager.alias.set_text("Unsaved draft");
        manager.search.grab_focus();
        assert!(manager.escape_keeps_open());
        assert!(manager.notice.text().contains("Press Esc again"));
        assert!(!manager.escape_keeps_open());

        // The user's own archive moves the conversation out of the Active
        // view: nothing else is selected, and the pane says why. (Archive
        // waits for the unsaved draft to be saved or reverted.)
        manager
            .list
            .select_row(manager.list.row_at_index(0).as_ref());
        manager.revert_organization();
        let archived = manager.selected_session().unwrap().id;
        assert!(manager.archive.is_sensitive());
        manager.archive_selected();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && manager.selected_session().is_some() {
            pump();
        }
        assert!(manager.selected_session().is_none(), "no substitute row");
        assert!(
            library
                .borrow()
                .snapshot()
                .facts(SessionProvider::Codex, &archived)
                .archived
        );
        assert!(
            manager.detail.text().contains(ARCHIVED_OUT_OF_VIEW),
            "{}",
            manager.detail.text()
        );

        if let Some(window) = manager.window.upgrade() {
            window.close();
        }
        parent.close();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
