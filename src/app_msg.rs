//! Top-level Relm4 application messages.
//!
//! Keeping the event vocabulary separate from the component implementation
//! makes the update loop easier to navigate without changing Relm4 ownership.

use crate::keybindings::Action;

#[derive(Debug, Clone)]
pub(crate) enum AppMsg {
    #[cfg(target_os = "linux")]
    PhoneNewTab,
    NewTab,
    NewTabInMode(crate::config::TerminalMode),
    #[cfg(anvil_shared_terminal)]
    NewSharedTerminalTab,
    ShowLocalSourcePreview,
    WorkspaceTick,
    WorkspaceAction(crate::workspace_navigation::Action),
    ResumeAgentSession(Box<crate::agent_sessions::ResumeRequest>),
    CloseTab(u64),
    ForceCloseTab(u64),
    ForceClosePane(u64),
    ForceCloseMarked(Vec<u64>),
    SelectTab(u64),
    NextTab,
    PrevTab,
    ToggleSidebar,
    ToggleFileTree,
    AgentWorkspaceVisible(bool),
    ToggleInspector,
    FocusShell,
    OpenCodexIde,
    MinimizeWindow,
    ToggleMaximizedWindow,
    WindowMaximized(bool),
    /// GTK toplevel activation changed. The app loop owns organism presence so
    /// delayed pane-focus messages cannot reclaim a body after deactivation.
    WindowActive(bool),
    Quit,
    ForceQuit,
    /// Ordinary idle close; new work during native withdrawal revokes it.
    GuardedQuit,
    EvaClosePoll,
    EvaCloseReady(u64, bool),
    Toast(String),
    /// Answer the Block-history sticky failure bar: ask every Block pane to
    /// retry load/save. Synchronous refusals raise the bar again.
    RetryBlockHistory,
    /// A toast whose button takes back what the notice reports. `pane_id` binds
    /// the recovery to the pane that raised it, so a toast still on screen after
    /// a tab switch cannot undo somewhere else.
    ToastWithUndo {
        pane_id: u64,
        message: String,
        button: String,
        undo: crate::terminal::NoticeUndo,
    },
    /// The button on such a toast was clicked.
    ApplyNoticeUndo {
        pane_id: u64,
        undo: crate::terminal::NoticeUndo,
    },
    CopyOutputOnly,
    Action(Action),
    /// A picker selection carries the displayed immutable profile, never a
    /// config index that a reload can redirect before this message is handled.
    ConnectPickedRemote(Box<crate::dialogs::remote_picker::CapturedRemoteProfile>),
    /// Result of the background "is a newer jsh published?" check. Boxed so one
    /// rare message does not widen every other variant.
    JshUpdateChecked(Box<jterm_core::jsh_install::Status>),
    /// Completion of the single-flight workflow cache refresh. Discovery and
    /// parsing happen off the GTK thread; the app loop owns the cache swap and
    /// any user-facing error.
    WorkflowRefreshFinished(Result<crate::workflows::LibraryScan, String>),
    ReloadConfig,
    PaneLaunched(u64),
    PaneLaunchFailed(u64, String),
    PaneExited(u64, u64, i32),
    PaneCwdChanged(u64, u64, String, bool),
    PaneRemoteSessionId(u64, String),
    RemoteReconnectTick(u64, u64),
    RemoteReconnectNow(u64, u32),
    PaneFocused(u64, u64),
    /// Local files or folders dropped on one concrete pane. The model
    /// validates every path, then pastes the quoted paths without Enter.
    FilesDropped {
        pane_id: u64,
        paths: Vec<std::path::PathBuf>,
    },
    /// A pane header was dropped onto another pane: exchange their positions
    /// in the split tree.
    SwapPanes {
        dragged: u64,
        target: u64,
    },
    /// Move the sole pane owned by an ordinary tab beside a target pane.
    /// Both identities remain stable while tab and pane indices may shift.
    MoveTabToPane {
        tab_id: u64,
        target_pane_id: u64,
        edge: crate::pane_header::PaneDropEdge,
    },
    /// Track a tab drag so a hover-previewed page can be restored when the
    /// source remains a tab (cancel, invalid drop, or ordinary reorder).
    TabDragStarted {
        source_tab_id: u64,
        drag_id: u64,
    },
    TabDragEnded {
        source_tab_id: u64,
        drag_id: u64,
    },
    /// Select a stable target after the pointer rests over its row long enough
    /// to expose that page's pane drop zones.
    PreviewTabDrop {
        source_tab_id: u64,
        target_tab_id: u64,
        drag_id: u64,
        hover_generation: u64,
    },
    /// Detach one pane from a split and promote it to an ordinary tab. A row
    /// drop supplies a stable anchor; blank tab-bar space leaves it absent.
    PromotePaneToTab {
        pane_id: u64,
        anchor_tab_id: Option<u64>,
        after: bool,
    },
    /// Periodic refresh of the split panes' status headers (cwd and the
    /// running command are polled, not pushed).
    RefreshPaneHeaders,
    RefreshSessionChrome,
    TitleChanged(u64, String),
    /// A program in the pane rang the terminal bell (BEL).
    Bell(u64),
    /// A block in the pane finished with a failure. Background tabs show it
    /// in the bell style; it is not a bell, so it never becomes a toast.
    CommandFailed(u64),
    Activity(u64),
    SettingsTheme(usize),
    SettingsFontDesc(String),
    SettingsFontScale(f64),
    SettingsUiFontSize(f64),
    SettingsUiFontScale(f64),
    /// Debounced write of a font scale already applied by the hotkey or
    /// Ctrl+wheel path.
    PersistFontScale,
    GroupFontStep(crate::font_groups::FontGroup, f64),
    SettingsOpacity(f64),
    SettingsScrollback(u32),
    SettingsTerminalMode(usize),
    SettingsBlockCompact(bool),
    SettingsShowWelcomeOnStartup(bool),
    SettingsWelcomeTheme(crate::welcome_scene::WelcomeTheme),
    SetWorkspaceWallpaper(crate::welcome_scene::WelcomeTheme),
    SettingsWorkspaceWallpaper(bool),
    SettingsWallpaperAnimation(bool),
    SettingsCommandHistory(bool),
    SettingsEvaCompanion(bool),
    SettingsAsciiOrganism(bool),
    SettingsAsciiOrganismCare(bool),
    SettingsAsciiOrganismMotion(u32),
    SettingsAiEnabled(bool),
    SettingsAiPanelVisible(bool),
    SettingsAiPanelWidth(u32),
    SettingsAgentEnabled(bool),
    SettingsCommandCorrection(bool),
    SettingsAiProvider(usize),
    SettingsAiModel(String),
    SettingsAiBaseUrl(String),
    SettingsAiKeyFile(String),
    SettingsAiMaxTokens(u32),
    SettingsAiRedactSecrets(bool),
    SettingsAiStream(bool),
    SettingsAgentMaxTurns(u32),
    SettingsNotifications(bool),
    SettingsRemoteClipboard(bool),
    SettingsRemoteHosts {
        expected: Vec<crate::config::RemoteHost>,
        hosts: Vec<crate::config::RemoteHost>,
    },
    SearchChanged {
        text: String,
        case_sensitive: bool,
    },
    SearchRepaintAfterReveal(u64),
    SearchNext,
    SearchPrev,
    SearchClose {
        restore_terminal_focus: bool,
    },
    FindInPane(u64),
    SearchStatus(u64, crate::search::SearchStatus),
    SetTabWidth(u32),
    RenameTab(u64, String),
    ReorderTab(u64, usize),
    TabRowAction(u64, crate::tab_strip::TabAction),
    SetTabFilter(String),
    ActivateTabFilter(String),
    DismissTabFilterDrawer,
    FileTreeActivateFile(std::path::PathBuf),
    FileTreePreview {
        path: std::path::PathBuf,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    /// Header location selector moved: 0 is Local, i > 0 is
    /// `config.remote_hosts[i - 1]`.
    FileTreeSelectLocation(usize),
    /// The background `start_dir` probe for a location switch answered.
    FileTreeLocationResolved {
        token: u64,
        location: crate::remote_fs::FsLocation,
        hosts: Vec<crate::config::RemoteHost>,
        result: Result<
            (std::path::PathBuf, crate::file_tree::DirectoryListing),
            crate::remote_fs::FsFailureKind,
        >,
    },
    /// An explicit Home navigation probe answered for the exact filesystem
    /// authority that was current when the shortcut/button was used.
    FileTreeHomeResolved {
        token: u64,
        intent: Box<crate::file_tree::FileTreeIntent>,
        start: Result<std::path::PathBuf, crate::remote_fs::FsFailureKind>,
    },
    /// A staged root/location scan answered. The live tree is mutated only by
    /// the matching successful result.
    FileTreeNavigationResolved {
        navigation: Box<crate::file_tree::PendingTreeNavigation>,
        listing: Result<crate::file_tree::DirectoryListing, crate::remote_fs::FsFailureKind>,
    },
    /// A non-destructive home probe for the active pane's process-observed SSH
    /// target answered. The app loop rechecks pane, process, token, and the
    /// user's file-tree navigation intent before exposing this location.
    FileTreeSshProbeResolved {
        pane_id: u64,
        token: u64,
        start: Result<crate::file_tree::SshFileTreeProbeResult, crate::remote_fs::FsFailureKind>,
    },
    /// Retry a failed non-destructive SSH-to-Files probe against the active
    /// pane's freshly observed process authority.
    FileTreeSshRetry {
        pane_id: u64,
        token: u64,
    },
    /// Context-menu requests; `dir: None` targets the current tree root.
    FileTreeNewFile {
        dir: Option<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeNewFolder {
        dir: Option<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeRename {
        path: std::path::PathBuf,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeDelete {
        paths: Vec<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeCopy {
        items: Vec<(std::path::PathBuf, bool)>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeCut {
        items: Vec<(std::path::PathBuf, bool)>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreePaste {
        dir: Option<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
        clipboard_token: u64,
    },
    /// OS file-manager drop onto the tree; `dir: None` targets the root.
    FileTreeImportPaths {
        paths: Vec<std::path::PathBuf>,
        dir: Option<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeRefresh {
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    /// Refresh exact materialized directories selected by row UI or stale
    /// snapshot re-expansion; unlike F5 this does not imply the root.
    FileTreeRefreshDirs {
        dirs: Vec<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    /// Focusable Retry action from the visible file-tree scan status.
    FileTreeRetry(crate::file_tree::DirectoryScanTarget),
    /// Open a local tab rooted at the browsed directory, or connect the exact
    /// validated managed profile selected by a remote file-tree location.
    FileTreeOpenTerminal {
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    /// The header filter entry's text changed ("" = filter cleared).
    FileTreeFilterChanged(String),
    /// Toggle visibility of dot-prefixed rows without rescanning.
    FileTreeShowHiddenChanged(bool),
    /// A background op or transfer finished; refresh these directories in
    /// place, preserving all other expansion.
    FileTreeOpSucceeded {
        dirs: Vec<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
        transfer_id: Option<u64>,
    },
    /// Dialog results, names already validated against `remote_fs` rules.
    FileTreeCreateNamed {
        dir: std::path::PathBuf,
        name: String,
        is_dir: bool,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeRenameNamed {
        src: std::path::PathBuf,
        name: String,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    FileTreeDeleteConfirmed {
        paths: Vec<std::path::PathBuf>,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    OpenNotebook(std::path::PathBuf),
    OpenAgent,
    OpenAgentSettings,
    AgentSend(String),
    AgentContinue,
    AgentNewTask,
    AgentStopRequest,
    AgentRetryRequest,
    AgentAttachContext,
    AgentClearContext,
    AgentReject(crate::agent::AgentProposalRef),
    AgentEditAndApprove(crate::agent::AgentProposalRef, String),
    AgentInsert(crate::agent::AgentProposalRef, String),
    AgentRefreshPrompt(crate::agent::AgentSessionEpoch),
    AgentLlmReply {
        request: crate::agent::AgentRequestRef,
        reply: Result<String, String>,
    },
    AgentBlockFinished {
        tab_id: u64,
        pane_id: u64,
        command: String,
        exit_code: i32,
        /// Whether the shell reported this completion or a boundary forced it
        /// closed. Command correction refuses to classify the latter: an
        /// inferred close can attribute the previous command's scrollback, and
        /// its status, to this one.
        completion_provenance: jterm_core::block_contract::CompletionProvenance,
        output_sample: String,
        agent_execution: Option<crate::agent::AgentExecutionRef>,
        duration_ms: Option<u64>,
    },
    AgentExecutionStartFailed {
        execution: crate::agent::AgentExecutionRef,
    },
    AgentClose,
    FileTreeGotoCwd,
    FileTreeGoUp,
    FileTreeGoHome,
    FileTreeGoBack,
    FileTreeGoForward,
    FileTreeNavigatePath(std::path::PathBuf),
    FileTreePathEntered(String),
    FileTreeOpenPathEntry,
    FileTreeTtlTick,
    /// Enter a materialized directory as the new tree root. The captured user
    /// intent prevents a stale row activation crossing a refresh/location.
    FileTreeEnterDirectory {
        path: std::path::PathBuf,
        intent: Box<crate::file_tree::FileTreeIntent>,
    },
    SetSidebarView(crate::config::SidebarView),
    PaletteTypeCommand(String, Option<u64>),
    PaletteAskAi(String),
    PaletteSuggestionReply {
        generation: u64,
        request_id: u64,
        reply: Result<String, String>,
    },
    PaletteSuggestionStop(u64),
    PaletteSuggestionRetry(u64),
    PaletteSuggestionInsert(u64),
    PaletteSuggestionDismiss(u64),
    CommandCorrectionLocalReply {
        pane_id: u64,
        generation: u64,
        candidate: Option<crate::command_correction::CorrectionCandidate>,
    },
    CommandCorrectionAiReply {
        pane_id: u64,
        generation: u64,
        reply: Result<String, String>,
    },
    CommandCorrectionAccept {
        pane_id: u64,
        generation: u64,
    },
    CommandCorrectionTimeout {
        pane_id: u64,
        generation: u64,
    },
    CommandCorrectionDismiss {
        pane_id: u64,
        generation: u64,
    },
    OpenAiPanel,
    AskAiAboutBlock(crate::ai::BlockContext, crate::ai::BlockAiIntent),
    /// The failed-block menu's Fix action, addressed to the pane that raised
    /// it (menu clicks can target a background pane).
    FixBlockWithAgent(u64),
    AiConversationSnapshot(String),
    AiPanelCloseRequested,
    NavigationWidthChanged(u32),
    AiPanelWidthChanged(u32),
    PersistSidebarWidths(u64),
    /// One staged action from the agent Tasks panel, executed against the
    /// live task domain at message time.
    TaskPanelAction(crate::agent_task_ui::TaskPanelAction),
    /// An approved Eva handoff: open the task composer prefilled.
    EvaHandoff(crate::eva_companion::EvaHandoff),
    EvaInspectTask(crate::eva_task_attention::Item),
    EvaContinueProject(crate::eva_companion::ProjectNavigation),
    /// Self-re-arming drain of native runtime events, worktree creation, and
    /// the diff worker.
    AgentTasksTick,
    #[cfg(all(target_os = "linux", feature = "eva-handoff-recovery"))]
    WorkspaceTasksReady(bool),
    PaletteRunWorkflow(std::path::PathBuf, Option<u64>),
    OpenCliTab(Action, Option<u64>),
    QuickSelect(Option<u64>),
    CopyCurrentDirectory(Option<u64>),
    CopyHistoryDirectory(String, Option<u64>),
    AsciiOrganismHello(Option<u64>),
    InspectAsciiOrganism(Option<u64>),
    SetVteCompanionExpanded(Option<u64>, bool),
    WorkflowInsertCommand {
        pane_id: u64,
        command: String,
    },
    Ignore,
}
