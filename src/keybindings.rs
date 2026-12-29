use gtk::gdk::{Key, ModifierType};
use jterm_core::keybindings::{is_unbind_token, parse, Chord, KeySym, Mods, NamedKey};
use relm4::gtk;
use std::collections::HashMap;

const LAST_USED_TAB_SHORTCUT: &str = "Ctrl+Alt+P";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct KeybindingOverrideIssue {
    /// Key inside `[keybindings]`, without the table prefix.
    pub(crate) key: String,
    pub(crate) message: String,
}

#[derive(Clone, Debug)]
struct ParsedOverride {
    key: String,
    action: Action,
    chord: Option<Chord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Action {
    NewTab,
    NewShellTab,
    NewBlockTab,
    NewUnifiedTab,
    NewChatTab,
    CloseTab,
    ClosePaneOrTab,
    Copy,
    QuickSelect,
    Paste,
    FontIncrease,
    FontDecrease,
    FontReset,
    OpacityIncrease,
    OpacityDecrease,
    ToggleSearch,
    ToggleCommandPalette,
    OpenVim9Ide,
    OpenPalette,
    OpenHistoryPalette,
    ToggleSettings,
    AsciiOrganismHello,
    InspectAsciiOrganism,
    AskEva,
    ExplainWithEva,
    ShowEvaNeedsYou,
    PauseEvaCloud,
    ExpandVteCompanion,
    CollapseVteCompanion,
    ReloadConfig,
    OpenWelcome,
    /// Install jsh, or update the installed one, in a dedicated tab.
    InstallJsh,
    ToggleSidebar,
    CopyCurrentDirectory,
    ToggleWorkspaceWallpaper,
    ShowWorkspaceWallpaper,
    HideWorkspaceWallpaper,
    ToggleWallpaperAnimation,
    NextWallpaper,
    PreviousWallpaper,
    SplitHorizontal,
    SplitVertical,
    PrevTab,
    NextTab,
    SwitchToLastUsedTab,
    ScrollUp,
    ScrollDown,
    CyclePaneFocusForward,
    CyclePaneFocusBackward,
    QuickSwitchTab(u8),
    ConnectRemote(u8),
    ShowRemotePicker,
    ShowRemoteDesktop,
    ResizePaneLeft,
    ResizePaneRight,
    ResizePaneUp,
    ResizePaneDown,
    TogglePaneZoom,
    /// Reset every split divider in the focused tab to an even share.
    /// Palette-only by default, like ember's PaneEqualize.
    EqualizePanes,
    /// Exchange the focused pane with the next one in visual order.
    /// Palette-only by default: frost's Ctrl+Shift+X is taken here.
    SwapPanes,
    MovePaneToNewTab,
    FocusPaneLeft,
    FocusPaneRight,
    FocusPaneUp,
    FocusPaneDown,
    FilterTabs,
    CloseSelectedTabs,
    MoveTabLeft,
    MoveTabRight,
    DuplicateTab,
    ToggleTabMarked,
    ToggleTabPinned,
    ToggleTabPlacement,
    FilterFailedBlocks,
    FilterSlowBlocks,
    FilterPinnedBlocks,
    ClearBlockFilter,
    /// Select every finished block in the active block-mode pane. Warp exposes
    /// this as a first-class block action rather than ordinary terminal text
    /// selection.
    SelectAllBlocks,
    /// Remove every finished block from the active block-mode pane.
    ClearBlocks,
    /// Restore the blocks removed by the most recent Clear Blocks.
    UndoClearBlocks,
    /// Remove the currently selected finished blocks. Delete is selection-
    /// owned in the pane and unbound by default so a running program keeps
    /// the key; the palette still exposes the action.
    DeleteSelectedBlocks,
    /// Fold every finished block's output away.
    CollapseAllBlocks,
    /// Unfold every finished block's output.
    ExpandAllBlocks,
    /// Fold or unfold only the explicit selection; palette-only by default.
    CollapseSelectedBlocks,
    ExpandSelectedBlocks,
    /// Fold or unfold the selected block (or the newest one).
    ToggleBlockCollapsed,
    /// Put the commands from the current block selection back into the live
    /// input editor, preserving terminal order for multi-selection.
    ReinputSelectedCommands,
    /// Jump to the previous / next pinned ("bookmarked") block. Warp parity:
    /// gives users persistent navigation targets through long sessions.
    JumpToPrevPinned,
    JumpToNextPinned,
    /// Jump to the previous / next failed (non-zero exit) block, mirroring the
    /// pinned-block navigation for error triage in long sessions.
    JumpToPrevFailed,
    JumpToNextFailed,
    /// Write every completed block to a timestamped Markdown / JSON file under
    /// the anvil data directory.
    ExportSessionMarkdown,
    ExportSessionJson,
    ToggleDebugDashboard,
    /// Show or hide the session-level AI panel. This is the canonical action
    /// exposed by defaults, shared configuration, and the command palette.
    ToggleAiPanel,
    /// Open the session-level AI panel for free-form questions about the
    /// current shell context without closing an already-visible panel.
    /// Retained for existing `open_ai_panel` configurations.
    OpenAiPanel,
    /// Send the selected finished Block command/output to the AI panel. The
    /// model response is displayed only; it is never inserted or executed.
    AskAiAboutSelectedBlock,
    /// Open the palette focused on parameterised command templates
    /// ("workflows", `:` prefix). Ctrl+Shift+M by default.
    OpenWorkflows,
    /// Open the multi-turn agent panel (Warp-style). Ctrl+Alt+G by default.
    OpenAgent,
    /// Browse and resume provider-owned Codex and Claude conversations.
    OpenAgentSessions,
    /// Focus the Codex CLI conversation list without resuming a session.
    OpenCodexSessions,
    /// Show the native project chooser without starting a conversation.
    OpenCodexIde,
    /// Start or resume an interactive CLI in a separate local terminal.
    OpenCodexCli,
    ResumeCodexCli,
    OpenAgyCli,
    ResumeAgyCli,
    /// Show or hide the native Codex agent Tasks panel (isolated-worktree
    /// tasks). Ctrl+Alt+Shift+T by default; requires `agent_tasks_enabled`.
    ToggleTasksPanel,
    /// Search command and output lines across all completed blocks.
    CrossBlockSearch,
    PreviousCommand,
    NextCommand,
    ReturnToLive,
    CopyCurrentCommand,
    CompareCommandOutput,
}

impl Action {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Action::NewTab => "New tab",
            Action::NewShellTab => "New Shell tab",
            Action::NewBlockTab => "New Block tab",
            Action::NewUnifiedTab => "New Unified tab",
            Action::NewChatTab => "New Chat tab",

            Action::CloseTab => "Close tab",
            Action::ClosePaneOrTab => "Close focused pane or tab",
            Action::Copy => "Copy",
            Action::QuickSelect => "Quick Select · Copy paths, URLs, addresses, hashes and UUIDs",
            Action::Paste => "Paste",
            Action::FontIncrease => "Font size increase",
            Action::FontDecrease => "Font size decrease",
            Action::FontReset => "Font size reset",
            Action::OpacityIncrease => "Opacity increase",
            Action::OpacityDecrease => "Opacity decrease",
            Action::ToggleSearch => "Toggle search",
            Action::ToggleCommandPalette => "Command palette",
            Action::OpenVim9Ide => "Open Vim9 IDE workbench",
            Action::OpenPalette => "Palette: search everything",
            Action::OpenHistoryPalette => "Palette: search history",
            Action::ToggleSettings => "Toggle settings panel",
            Action::AsciiOrganismHello => "Say hello to ASCII organism",
            Action::InspectAsciiOrganism => "Inspect ASCII companion",
            Action::AskEva => jterm_core::keybindings::EvaAction::Ask.title(),
            Action::ExplainWithEva => jterm_core::keybindings::EvaAction::ExplainSelection.title(),
            Action::ShowEvaNeedsYou => jterm_core::keybindings::EvaAction::NeedsYou.title(),
            Action::PauseEvaCloud => jterm_core::keybindings::EvaAction::PauseCloud.title(),
            Action::ExpandVteCompanion => "Expand VTE neutral companion",
            Action::CollapseVteCompanion => "Collapse VTE neutral companion",
            Action::ReloadConfig => "Reload configuration",
            Action::OpenWelcome => "Open welcome & quick start",
            Action::InstallJsh => "Install or update jsh (jterm's shell)",
            Action::ToggleSidebar => "Toggle sidebar",
            Action::CopyCurrentDirectory => "Copy current directory",
            Action::ToggleWorkspaceWallpaper => "Toggle workspace wallpaper",
            Action::ShowWorkspaceWallpaper => "Show wallpaper",
            Action::HideWorkspaceWallpaper => "Hide wallpaper",
            Action::ToggleWallpaperAnimation => "Toggle wallpaper animation",
            Action::NextWallpaper => "Next wallpaper",
            Action::PreviousWallpaper => "Previous wallpaper",
            Action::SplitHorizontal => "Split left/right",
            Action::SplitVertical => "Split top/bottom",
            Action::PrevTab => "Previous tab",
            Action::NextTab => "Next tab",
            Action::SwitchToLastUsedTab => "Switch to last used tab",
            Action::ScrollUp => "Scroll up",
            Action::ScrollDown => "Scroll down",
            Action::CyclePaneFocusForward => "Cycle pane focus forward",
            Action::CyclePaneFocusBackward => "Cycle pane focus backward",
            Action::QuickSwitchTab(n) => match n {
                0 => "Switch to tab 1",
                1 => "Switch to tab 2",
                2 => "Switch to tab 3",
                3 => "Switch to tab 4",
                4 => "Switch to tab 5",
                5 => "Switch to tab 6",
                6 => "Switch to tab 7",
                7 => "Switch to tab 8",
                8 => "Switch to tab 9",
                _ => "Switch to last tab",
            },
            Action::ConnectRemote(index) => match index {
                0 => "Connect to remote host 1",
                1 => "Connect to remote host 2",
                2 => "Connect to remote host 3",
                3 => "Connect to remote host 4",
                4 => "Connect to remote host 5",
                5 => "Connect to remote host 6",
                6 => "Connect to remote host 7",
                7 => "Connect to remote host 8",
                _ => "Connect to remote host 9",
            },
            Action::ShowRemotePicker => "Connect to remote host…",
            Action::ShowRemoteDesktop => "Remote desktop…",
            Action::ResizePaneLeft => "Resize pane left",
            Action::ResizePaneRight => "Resize pane right",
            Action::ResizePaneUp => "Resize pane up",
            Action::ResizePaneDown => "Resize pane down",
            Action::TogglePaneZoom => "Toggle pane zoom",
            Action::EqualizePanes => "Equalize pane sizes",
            Action::SwapPanes => "Swap with next pane",
            Action::MovePaneToNewTab => "Move pane to new tab",
            Action::FocusPaneLeft => "Focus pane left",
            Action::FocusPaneRight => "Focus pane right",
            Action::FocusPaneUp => "Focus pane up",
            Action::FocusPaneDown => "Focus pane down",
            Action::FilterTabs => "Filter tabs",
            Action::CloseSelectedTabs => "Close selected tabs",
            Action::MoveTabLeft => "Move tab left",
            Action::MoveTabRight => "Move tab right",
            Action::DuplicateTab => "Duplicate tab",
            Action::ToggleTabMarked => "Toggle tab marked",
            Action::ToggleTabPinned => "Toggle tab pinned",
            Action::ToggleTabPlacement => "Toggle tab placement (sidebar/top)",
            // These actions navigate to the first matching block; they do not
            // hide unrelated blocks. Name them accurately in the palette so a
            // shortcut never appears to have silently failed.
            Action::FilterFailedBlocks => "Jump to first failed block",
            Action::FilterSlowBlocks => "Jump to first slow block",
            Action::FilterPinnedBlocks => "Jump to first pinned block",
            Action::JumpToPrevPinned => "Jump to previous pinned block",
            Action::JumpToNextPinned => "Jump to next pinned block",
            Action::JumpToPrevFailed => "Jump to previous failed block",
            Action::JumpToNextFailed => "Jump to next failed block",
            Action::ExportSessionMarkdown => "Export session as Markdown file",
            Action::ExportSessionJson => "Export session as JSON file",
            Action::ClearBlockFilter => "Jump to oldest block",
            Action::SelectAllBlocks => "Select all blocks",
            Action::ClearBlocks => "Clear blocks",
            Action::UndoClearBlocks => "Undo clear blocks",
            Action::DeleteSelectedBlocks => "Delete selected blocks",
            Action::CollapseAllBlocks => "Collapse all blocks",
            Action::ExpandAllBlocks => "Expand all blocks",
            Action::CollapseSelectedBlocks => "Collapse selected output",
            Action::ExpandSelectedBlocks => "Expand selected output",
            Action::ToggleBlockCollapsed => "Collapse or expand block",
            Action::ReinputSelectedCommands => "Reinput selected commands",
            Action::ToggleDebugDashboard => "Toggle debug dashboard",
            Action::ToggleAiPanel => "Toggle AI panel",
            Action::OpenAiPanel => "Open AI panel",
            Action::AskAiAboutSelectedBlock => "Ask AI about selected block",
            Action::OpenWorkflows => "Open workflows",
            Action::OpenAgentSessions => "Agent Sessions: browse and resume Codex / Claude",
            Action::OpenCodexSessions => "Show Codex CLI conversations",
            Action::OpenCodexIde => "Show Codex IDE",
            Action::OpenCodexCli => "Open Codex CLI in new tab",
            Action::ResumeCodexCli => "Resume Codex CLI in new tab",
            Action::OpenAgyCli => "Open agy CLI in new tab",
            Action::ResumeAgyCli => "Resume agy CLI in new tab",
            Action::OpenAgent => "Toggle Shell Agent",
            Action::ToggleTasksPanel => "Toggle agent Tasks panel",
            Action::CrossBlockSearch => "Search across blocks (ripgrep)",
            Action::PreviousCommand => "Previous command",
            Action::NextCommand => "Next command",
            Action::ReturnToLive => "Return to live input",
            Action::CopyCurrentCommand => "Copy current command",
            Action::CompareCommandOutput => "Compare command output",
        }
    }

    pub(crate) fn config_key(&self) -> Option<&'static str> {
        match self {
            Action::NewTab => Some("new_tab"),
            Action::NewShellTab => Some("new_shell_tab"),
            Action::NewBlockTab => Some("new_block_tab"),
            Action::NewUnifiedTab => Some("new_unified_tab"),
            Action::NewChatTab => Some("new_chat_tab"),

            Action::CloseTab => Some("close_tab"),
            Action::ClosePaneOrTab => Some("close_pane_or_tab"),
            Action::Copy => Some("copy"),
            Action::QuickSelect => Some("quick_select"),
            Action::Paste => Some("paste"),
            Action::FontIncrease => Some("font_increase"),
            Action::FontDecrease => Some("font_decrease"),
            Action::FontReset => Some("font_reset"),
            Action::OpacityIncrease => Some("opacity_increase"),
            Action::OpacityDecrease => Some("opacity_decrease"),
            Action::ToggleSearch => Some("toggle_search"),
            Action::ToggleCommandPalette => Some("toggle_command_palette"),
            Action::OpenVim9Ide => Some("open_vim9_ide"),
            Action::OpenPalette => Some("open_palette"),
            Action::OpenHistoryPalette => Some("open_history_palette"),
            Action::ToggleSettings => Some("toggle_settings"),
            Action::AsciiOrganismHello => Some("ascii_organism_hello"),
            Action::InspectAsciiOrganism => Some("inspect_ascii_organism"),
            Action::AskEva => Some("ask_eva"),
            Action::ExplainWithEva => Some("explain_with_eva"),
            Action::ShowEvaNeedsYou => Some("show_eva_needs_you"),
            Action::PauseEvaCloud => Some("pause_eva_cloud"),
            Action::ExpandVteCompanion | Action::CollapseVteCompanion => None,
            Action::ReloadConfig => Some("reload_config"),
            Action::OpenWelcome => None,
            // Palette-only: too rare to spend a chord on.
            Action::InstallJsh => None,
            Action::ToggleSidebar => Some("toggle_sidebar"),
            Action::CopyCurrentDirectory => Some("copy_current_directory"),
            Action::ToggleWorkspaceWallpaper => Some("toggle_workspace_wallpaper"),
            Action::ShowWorkspaceWallpaper => Some("show_workspace_wallpaper"),
            Action::HideWorkspaceWallpaper => Some("hide_workspace_wallpaper"),
            Action::ToggleWallpaperAnimation => Some("toggle_wallpaper_animation"),
            Action::NextWallpaper => Some("next_wallpaper"),
            Action::PreviousWallpaper => Some("previous_wallpaper"),
            Action::SplitHorizontal => Some("split_horizontal"),
            Action::SplitVertical => Some("split_vertical"),
            Action::PrevTab => Some("prev_tab"),
            Action::NextTab => Some("next_tab"),
            Action::SwitchToLastUsedTab => Some("switch_to_last_used_tab"),
            Action::ScrollUp => Some("scroll_up"),
            Action::ScrollDown => Some("scroll_down"),
            Action::CyclePaneFocusForward => Some("cycle_pane_focus_forward"),
            Action::CyclePaneFocusBackward => Some("cycle_pane_focus_backward"),
            Action::QuickSwitchTab(_) => None,
            Action::ConnectRemote(index) => match index {
                0 => Some("connect_remote_1"),
                1 => Some("connect_remote_2"),
                2 => Some("connect_remote_3"),
                3 => Some("connect_remote_4"),
                4 => Some("connect_remote_5"),
                5 => Some("connect_remote_6"),
                6 => Some("connect_remote_7"),
                7 => Some("connect_remote_8"),
                8 => Some("connect_remote_9"),
                _ => None,
            },
            Action::ShowRemotePicker => Some("show_remote_picker"),
            Action::ShowRemoteDesktop => Some("show_remote_desktop"),
            Action::ResizePaneLeft => Some("resize_pane_left"),
            Action::ResizePaneRight => Some("resize_pane_right"),
            Action::ResizePaneUp => Some("resize_pane_up"),
            Action::ResizePaneDown => Some("resize_pane_down"),
            Action::TogglePaneZoom => Some("toggle_pane_zoom"),
            Action::EqualizePanes => Some("equalize_panes"),
            Action::SwapPanes => Some("swap_panes"),
            Action::MovePaneToNewTab => Some("move_pane_to_new_tab"),
            Action::FocusPaneLeft => Some("focus_pane_left"),
            Action::FocusPaneRight => Some("focus_pane_right"),
            Action::FocusPaneUp => Some("focus_pane_up"),
            Action::FocusPaneDown => Some("focus_pane_down"),
            Action::FilterTabs => Some("filter_tabs"),
            Action::CloseSelectedTabs => Some("close_selected_tabs"),
            Action::MoveTabLeft => Some("move_tab_left"),
            Action::MoveTabRight => Some("move_tab_right"),
            Action::DuplicateTab => Some("duplicate_tab"),
            Action::ToggleTabMarked => Some("toggle_tab_marked"),
            Action::ToggleTabPinned => Some("toggle_tab_pinned"),
            Action::ToggleTabPlacement => Some("toggle_tab_placement"),
            Action::FilterFailedBlocks => Some("filter_failed_blocks"),
            Action::FilterSlowBlocks => Some("filter_slow_blocks"),
            Action::FilterPinnedBlocks => Some("filter_pinned_blocks"),
            Action::JumpToPrevPinned => Some("jump_to_prev_pinned"),
            Action::JumpToNextPinned => Some("jump_to_next_pinned"),
            Action::JumpToPrevFailed => Some("jump_to_prev_failed"),
            Action::JumpToNextFailed => Some("jump_to_next_failed"),
            Action::ExportSessionMarkdown => Some("export_session_markdown"),
            Action::ExportSessionJson => Some("export_session_json"),
            Action::ClearBlockFilter => Some("clear_block_filter"),
            Action::SelectAllBlocks => Some("select_all_blocks"),
            Action::ClearBlocks => Some("clear_blocks"),
            Action::UndoClearBlocks => Some("undo_clear_blocks"),
            Action::DeleteSelectedBlocks => Some("delete_selected_blocks"),
            Action::CollapseAllBlocks => Some("collapse_all_blocks"),
            Action::ExpandAllBlocks => Some("expand_all_blocks"),
            Action::CollapseSelectedBlocks => Some("collapse_selected_blocks"),
            Action::ExpandSelectedBlocks => Some("expand_selected_blocks"),
            Action::ToggleBlockCollapsed => Some("toggle_block_collapsed"),
            Action::ReinputSelectedCommands => Some("reinput_selected_commands"),
            Action::ToggleDebugDashboard => Some("toggle_debug_dashboard"),
            Action::ToggleAiPanel => Some("toggle_ai_panel"),
            Action::OpenAiPanel => Some("open_ai_panel"),
            Action::AskAiAboutSelectedBlock => Some("ask_ai_about_selected_block"),
            Action::OpenWorkflows => Some("open_workflows"),
            Action::OpenAgentSessions => Some("open_agent_sessions"),
            Action::OpenCodexSessions => Some("open_codex_sessions"),
            Action::OpenCodexIde => Some("open_codex_ide"),
            Action::OpenCodexCli => Some("open_codex_cli"),
            Action::ResumeCodexCli => Some("resume_codex_cli"),
            Action::OpenAgyCli => Some("open_agy_cli"),
            Action::ResumeAgyCli => Some("resume_agy_cli"),
            Action::OpenAgent => Some("open_agent"),
            Action::ToggleTasksPanel => Some("toggle_tasks_panel"),
            Action::CrossBlockSearch => Some("cross_block_search"),
            Action::PreviousCommand => Some("previous_command"),
            Action::NextCommand => Some("next_command"),
            Action::ReturnToLive => Some("return_to_live"),
            Action::CopyCurrentCommand => Some("copy_current_command"),
            Action::CompareCommandOutput => Some("compare_command_output"),
        }
    }

    /// Resolve the visibility requested by an AI-panel action. Keeping this
    /// tiny policy pure makes it difficult for the keyboard and palette
    /// dispatch paths to accidentally turn the legacy open action into a
    /// toggle (or vice versa).
    pub(crate) fn ai_panel_target_visibility(self, currently_visible: bool) -> Option<bool> {
        match self {
            Action::ToggleAiPanel => Some(!currently_visible),
            Action::OpenAiPanel => Some(true),
            _ => None,
        }
    }

    pub(crate) fn all_actions() -> Vec<Action> {
        vec![
            Action::NewTab,
            Action::NewShellTab,
            Action::NewBlockTab,
            Action::NewUnifiedTab,
            Action::NewChatTab,
            Action::CloseTab,
            Action::ClosePaneOrTab,
            Action::Copy,
            Action::QuickSelect,
            Action::Paste,
            Action::FontIncrease,
            Action::FontDecrease,
            Action::FontReset,
            Action::OpacityIncrease,
            Action::OpacityDecrease,
            Action::ToggleSearch,
            Action::ToggleCommandPalette,
            Action::OpenVim9Ide,
            Action::OpenPalette,
            Action::OpenHistoryPalette,
            Action::ToggleSettings,
            Action::AsciiOrganismHello,
            Action::InspectAsciiOrganism,
            Action::AskEva,
            Action::ExplainWithEva,
            Action::ShowEvaNeedsYou,
            Action::PauseEvaCloud,
            Action::ExpandVteCompanion,
            Action::CollapseVteCompanion,
            Action::ReloadConfig,
            Action::OpenWelcome,
            Action::InstallJsh,
            Action::ToggleSidebar,
            Action::CopyCurrentDirectory,
            Action::ToggleWorkspaceWallpaper,
            Action::ShowWorkspaceWallpaper,
            Action::HideWorkspaceWallpaper,
            Action::ToggleWallpaperAnimation,
            Action::NextWallpaper,
            Action::PreviousWallpaper,
            Action::SplitHorizontal,
            Action::SplitVertical,
            Action::PrevTab,
            Action::NextTab,
            Action::SwitchToLastUsedTab,
            Action::ScrollUp,
            Action::ScrollDown,
            Action::CyclePaneFocusForward,
            Action::CyclePaneFocusBackward,
            Action::ConnectRemote(0),
            Action::ConnectRemote(1),
            Action::ConnectRemote(2),
            Action::ConnectRemote(3),
            Action::ConnectRemote(4),
            Action::ConnectRemote(5),
            Action::ConnectRemote(6),
            Action::ConnectRemote(7),
            Action::ConnectRemote(8),
            Action::ShowRemotePicker,
            Action::ShowRemoteDesktop,
            Action::ResizePaneLeft,
            Action::ResizePaneRight,
            Action::ResizePaneUp,
            Action::ResizePaneDown,
            Action::TogglePaneZoom,
            Action::EqualizePanes,
            Action::SwapPanes,
            Action::MovePaneToNewTab,
            Action::FocusPaneLeft,
            Action::FocusPaneRight,
            Action::FocusPaneUp,
            Action::FocusPaneDown,
            Action::FilterTabs,
            Action::CloseSelectedTabs,
            Action::MoveTabLeft,
            Action::MoveTabRight,
            Action::DuplicateTab,
            Action::ToggleTabMarked,
            Action::ToggleTabPinned,
            Action::ToggleTabPlacement,
            Action::FilterFailedBlocks,
            Action::FilterSlowBlocks,
            Action::FilterPinnedBlocks,
            Action::JumpToPrevPinned,
            Action::JumpToNextPinned,
            Action::JumpToPrevFailed,
            Action::JumpToNextFailed,
            Action::ExportSessionMarkdown,
            Action::ExportSessionJson,
            Action::ClearBlockFilter,
            Action::SelectAllBlocks,
            Action::ClearBlocks,
            Action::UndoClearBlocks,
            Action::DeleteSelectedBlocks,
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::CollapseSelectedBlocks,
            Action::ExpandSelectedBlocks,
            Action::ToggleBlockCollapsed,
            Action::ReinputSelectedCommands,
            Action::ToggleDebugDashboard,
            Action::ToggleAiPanel,
            Action::OpenAiPanel,
            Action::AskAiAboutSelectedBlock,
            Action::OpenWorkflows,
            Action::OpenAgent,
            Action::OpenCodexSessions,
            Action::OpenCodexIde,
            Action::OpenCodexCli,
            Action::ResumeCodexCli,
            Action::OpenAgyCli,
            Action::ResumeAgyCli,
            Action::OpenAgentSessions,
            Action::ToggleTasksPanel,
            Action::CrossBlockSearch,
            Action::PreviousCommand,
            Action::NextCommand,
            Action::ReturnToLive,
            Action::CopyCurrentCommand,
            Action::CompareCommandOutput,
        ]
    }

    /// Resolve both anvil's canonical config keys and Forge's spellings, so
    /// one shared `[keybindings]` table works in both frontends. Canonical
    /// keys remain the values returned by [`Self::config_key`].
    pub(crate) fn from_config_key(key: &str) -> Option<Action> {
        if key == "agent:sessions" {
            return Some(Action::OpenAgentSessions);
        }
        let alias = match key {
            "agent:launch:codex" => Some(Action::OpenCodexCli),
            "agent:resume:codex" => Some(Action::ResumeCodexCli),
            "agent:launch:agy" => Some(Action::OpenAgyCli),
            "agent:resume:agy" => Some(Action::ResumeAgyCli),
            "edit:quick_select" => Some(Action::QuickSelect),
            "block:collapse_selected" => Some(Action::CollapseSelectedBlocks),
            "block:expand_selected" => Some(Action::ExpandSelectedBlocks),
            "history_palette" => Some(Action::OpenHistoryPalette),
            "workflows_palette" => Some(Action::OpenWorkflows),
            _ => None,
        };
        alias.or_else(|| {
            Self::all_actions()
                .into_iter()
                .find(|action| action.config_key() == Some(key))
        })
    }
}

pub(crate) use jterm_core::pane_layout::PaneDirection as Direction;

/// Translate a GTK key event into a toolkit-neutral [`Chord`], or `None`
/// for keysyms no chord string can name (numpad keysyms, bare modifiers,
/// dead keys).
///
/// Chord parsing, display, and hashing live in `jterm_core::keybindings`;
/// this function is the only place GTK key facts remain:
///
/// - Only Ctrl/Shift/Alt are extracted from the modifier state, exactly
///   as before the migration: a chord still fires with Super or a lock
///   modifier held, and `super+...` config chords parse but never match.
/// - `ISO_Left_Tab` (what GTK reports for Shift+Tab) folds to `Tab`.
/// - `KP_*` keysyms (numpad digits, `KP_Enter`, `KP_Add`, ...) are
///   excluded rather than folded onto the main row — numpad folding is
///   not done at this edge today, and no chord string could name these
///   keysyms before the migration either.
/// - Letters, digits, and symbols map via `Key::to_unicode()`, lowercased
///   to match the core invariant that `KeySym::Char` holds lowercase.
/// - `F1`..`F24` map via the keysym name.
pub(crate) fn chord_from_gdk(keyval: Key, state: ModifierType) -> Option<Chord> {
    let mods = Mods {
        ctrl: state.contains(ModifierType::CONTROL_MASK),
        shift: state.contains(ModifierType::SHIFT_MASK),
        alt: state.contains(ModifierType::ALT_MASK),
        sup: false,
    };
    let key = keysym_from_gdk(keyval)?;
    Some(Chord { mods, key })
}

fn keysym_from_gdk(keyval: Key) -> Option<KeySym> {
    let named = match keyval {
        Key::Tab | Key::ISO_Left_Tab => Some(NamedKey::Tab),
        Key::Escape => Some(NamedKey::Escape),
        Key::Return => Some(NamedKey::Return),
        Key::space => Some(NamedKey::Space),
        Key::BackSpace => Some(NamedKey::Backspace),
        Key::Delete => Some(NamedKey::Delete),
        Key::Home => Some(NamedKey::Home),
        Key::End => Some(NamedKey::End),
        Key::Insert => Some(NamedKey::Insert),
        Key::Page_Up => Some(NamedKey::PageUp),
        Key::Page_Down => Some(NamedKey::PageDown),
        Key::Up => Some(NamedKey::Up),
        Key::Down => Some(NamedKey::Down),
        Key::Left => Some(NamedKey::Left),
        Key::Right => Some(NamedKey::Right),
        _ => None,
    };
    if let Some(named) = named {
        return Some(KeySym::Named(named));
    }
    if let Some(name) = keyval.name() {
        // KP_Enter and the other numpad keysyms stay unmatchable, as they
        // were before the migration (KP_1 must not alias Ctrl+1).
        if name.starts_with("KP_") {
            return None;
        }
        // F25+ exists in GDK, but no chord string can name it.
        if let Some(n) = name
            .strip_prefix('F')
            .and_then(|digits| digits.parse::<u8>().ok())
            .filter(|n| (1..=24).contains(n))
        {
            return Some(KeySym::Function(n));
        }
    }
    // Printable keys, lowercased to the core `Char` invariant. A
    // character whose lowercase expands to multiple chars is unmatchable
    // by `parse` and is dropped, mirroring the parser's rejection.
    let c = keyval.to_unicode().filter(|c| !c.is_control())?;
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lc), None) => Some(KeySym::Char(lc)),
        _ => None,
    }
}

#[derive(Clone)]
pub(crate) struct KeybindingMap {
    pub(crate) bindings: HashMap<Chord, Action>,
}

impl KeybindingMap {
    pub(crate) fn from_defaults() -> Self {
        let mut bindings = HashMap::new();

        let mut bind = |s: &str, action: Action| {
            if let Ok(chord) = parse(s) {
                bindings.insert(chord, action);
            }
        };

        // Existing keybindings
        bind("Ctrl+Shift+T", Action::NewTab);
        bind("Ctrl+Shift+W", Action::ClosePaneOrTab);
        bind("Ctrl+Shift+C", Action::Copy);
        bind("Ctrl+Shift+Space", Action::QuickSelect);
        bind("Ctrl+Shift+V", Action::Paste);
        bind("Shift+Insert", Action::Paste);
        bind("Ctrl+=", Action::FontIncrease);
        bind("Ctrl+minus", Action::FontDecrease);
        bind("Ctrl+0", Action::FontReset);
        bind("Ctrl+Alt+=", Action::OpacityIncrease);
        bind("Ctrl+Alt+minus", Action::OpacityDecrease);
        bind("Ctrl+Shift+F", Action::ToggleSearch);
        bind("Ctrl+Shift+P", Action::ToggleCommandPalette);
        bind("Ctrl+Alt+I", Action::OpenVim9Ide);
        // Preserve Ctrl+R and Ctrl+P for shell/readline history navigation.
        bind("Ctrl+Shift+H", Action::OpenHistoryPalette);
        bind("Ctrl+Shift+O", Action::ToggleSettings);
        bind("Ctrl+Shift+R", Action::ReloadConfig);
        bind("Ctrl+backslash", Action::ToggleSidebar);
        bind("Ctrl+Shift+L", Action::FilterTabs);
        // The one bound failure chord steps, with wraparound. Bound to
        // `FilterFailedBlocks` it re-landed on the oldest failure however many
        // times it was pressed, which reads as a dead key in the exact session
        // that has more than one failure to look at. `FilterFailedBlocks` keeps
        // its jump-to-oldest meaning in the palette and in `[keybindings]`.
        bind("Ctrl+Shift+X", Action::JumpToNextFailed);
        bind("Ctrl+Shift+N", Action::ClearBlockFilter);
        bind("Ctrl+Shift+A", Action::SelectAllBlocks);
        bind("Ctrl+Shift+K", Action::ClearBlocks);
        bind("Ctrl+Shift+I", Action::ReinputSelectedCommands);
        bind("Ctrl+Shift+E", Action::SplitHorizontal);
        bind("Ctrl+Shift+D", Action::SplitVertical);
        bind("Ctrl+Shift+Tab", Action::PrevTab);
        bind("Ctrl+Tab", Action::NextTab);
        bind(LAST_USED_TAB_SHORTCUT, Action::SwitchToLastUsedTab);
        bind("Ctrl+Up", Action::ScrollUp);
        bind("Ctrl+Down", Action::ScrollDown);
        bind("Ctrl+PageUp", Action::PrevTab);
        bind("Ctrl+PageDown", Action::NextTab);
        for digit in 1..=8u8 {
            bind(&format!("Ctrl+{digit}"), Action::QuickSwitchTab(digit - 1));
        }
        bind("Ctrl+9", Action::QuickSwitchTab(9));
        bind("Ctrl+Shift+S", Action::ShowRemotePicker);

        bind("Ctrl+Alt+Shift+Left", Action::ResizePaneLeft);
        bind("Ctrl+Alt+Shift+Right", Action::ResizePaneRight);
        bind("Ctrl+Alt+Shift+Up", Action::ResizePaneUp);
        bind("Ctrl+Alt+Shift+Down", Action::ResizePaneDown);
        // Keep Warp's Ctrl+Shift+B available for block bookmarks.
        bind("Ctrl+Alt+B", Action::ToggleTabPlacement);
        bind("Ctrl+Shift+Z", Action::TogglePaneZoom);
        bind("Ctrl+Shift+!", Action::MovePaneToNewTab);
        bind("F12", Action::ToggleDebugDashboard);
        bind("Ctrl+Alt+Left", Action::FocusPaneLeft);
        bind("Ctrl+Alt+Right", Action::FocusPaneRight);
        bind("Ctrl+Alt+Up", Action::FocusPaneUp);
        bind("Ctrl+Alt+Down", Action::FocusPaneDown);
        // Letter fallbacks remain usable when GNOME reserves Ctrl+Alt+Arrow.
        bind("Ctrl+Alt+H", Action::FocusPaneLeft);
        bind("Ctrl+Alt+J", Action::FocusPaneDown);
        bind("Ctrl+Alt+K", Action::FocusPaneUp);
        bind("Ctrl+Alt+L", Action::FocusPaneRight);
        bind("Ctrl+Alt+Shift+H", Action::ResizePaneLeft);
        bind("Ctrl+Alt+Shift+J", Action::ResizePaneDown);
        bind("Ctrl+Alt+Shift+K", Action::ResizePaneUp);
        bind("Ctrl+Alt+Shift+L", Action::ResizePaneRight);
        // Spelled in the family's canonical modifier order — the same order
        // `Chord::display` renders and README/config.toml.example print — so
        // the source, the docs and the UI all name one chord. The AI chat
        // panel answers to it in anvil, forge and frost alike.
        bind("Ctrl+Shift+Alt+A", Action::ToggleAiPanel);
        bind("Ctrl+Shift+Q", Action::AskAiAboutSelectedBlock);
        bind("Ctrl+Shift+M", Action::OpenWorkflows);
        bind("Ctrl+Alt+G", Action::OpenAgent);
        bind("Ctrl+Alt+Shift+G", Action::OpenAgentSessions);
        bind("Ctrl+Alt+Shift+T", Action::ToggleTasksPanel);
        bind("Ctrl+Shift+G", Action::CrossBlockSearch);

        KeybindingMap { bindings }
    }

    /// Build the complete effective map from defaults and a user table.
    /// Runtime loading calls this so a table rejected by the atomic apply
    /// falls back as a whole instead of partially applying.
    pub(crate) fn from_user_overrides(
        table: &toml::Table,
    ) -> Result<Self, Vec<KeybindingOverrideIssue>> {
        let mut map = Self::from_defaults();
        map.apply_user_overrides(table)?;
        Ok(map)
    }

    /// Atomically apply a complete `[keybindings]` table.
    ///
    /// Every overridden action is removed from a candidate map before any new
    /// chord is checked. This permits intentional swaps and transfers when both
    /// sides are present in the same table, while rejecting an override that
    /// steals a chord from an unchanged default. `self` is unchanged on every
    /// error, including parse/type errors and effective-map collisions.
    pub(crate) fn apply_user_overrides(
        &mut self,
        table: &toml::Table,
    ) -> Result<(), Vec<KeybindingOverrideIssue>> {
        let mut issues = Vec::new();
        let mut parsed = Vec::new();
        let mut overridden_actions: HashMap<Action, String> = HashMap::new();

        for (config_key, value) in table {
            let Some(action) = Action::from_config_key(config_key) else {
                issues.push(KeybindingOverrideIssue {
                    key: config_key.clone(),
                    message: "unknown action".to_string(),
                });
                continue;
            };

            if let Some(previous) = overridden_actions.insert(action, config_key.clone()) {
                issues.push(KeybindingOverrideIssue {
                    key: config_key.clone(),
                    message: format!(
                        "duplicates keybindings.{previous}; both names configure '{}'",
                        action.name()
                    ),
                });
                continue;
            }

            // `false` and the shared unbind tokens (empty string, "false",
            // "none", "disabled", "unbind") intentionally leave the action
            // unbound. This makes it possible to resolve a desktop/window-
            // manager conflict without inventing a dummy chord.
            if value.as_bool() == Some(false) {
                parsed.push(ParsedOverride {
                    key: config_key.clone(),
                    action,
                    chord: None,
                });
                continue;
            }
            let Some(key_str) = value.as_str() else {
                issues.push(KeybindingOverrideIssue {
                    key: config_key.clone(),
                    message: "expected a chord string or false".to_string(),
                });
                continue;
            };
            if is_unbind_token(key_str) {
                parsed.push(ParsedOverride {
                    key: config_key.clone(),
                    action,
                    chord: None,
                });
                continue;
            }

            let chord = match parse(key_str) {
                Ok(chord) => chord,
                Err(e) => {
                    issues.push(KeybindingOverrideIssue {
                        key: config_key.clone(),
                        message: e.to_string(),
                    });
                    continue;
                }
            };
            parsed.push(ParsedOverride {
                key: config_key.clone(),
                action,
                chord: Some(chord),
            });
        }

        let mut candidate = self.clone();
        for action in overridden_actions.keys() {
            candidate.bindings.retain(|_, bound| bound != action);
        }

        // Older sample configs suggested Ctrl+Alt+P for open_palette. Never
        // invalidate a previously valid table because of this new default.
        // Also preserve the implicit Alt+Copy shortcut for a custom Ctrl+P.
        let recent = parse(LAST_USED_TAB_SHORTCUT).expect("valid last-used tab shortcut");
        if candidate.lookup(&recent) == Some(Action::SwitchToLastUsedTab)
            && parsed.iter().any(|entry| {
                entry.chord.is_some_and(|mut chord| {
                    if entry.action == Action::Copy {
                        chord.mods.alt = true;
                    }
                    chord == recent
                })
            })
        {
            candidate.bindings.remove(&recent);
        }

        let mut requested: HashMap<Chord, (&str, Action)> = HashMap::new();
        for requested_override in &parsed {
            let Some(chord) = requested_override.chord else {
                continue;
            };
            if let Some((previous_key, previous_action)) =
                requested.insert(chord, (&requested_override.key, requested_override.action))
            {
                issues.push(KeybindingOverrideIssue {
                    key: requested_override.key.clone(),
                    message: format!(
                        "{} uses the same chord as keybindings.{previous_key} ('{}'); assign different chords",
                        chord.display(),
                        previous_action.name()
                    ),
                });
            }
            if let Some(existing) = candidate.bindings.get(&chord).copied() {
                let owner = existing.config_key().map_or_else(
                    || format!("the non-configurable default action '{}'", existing.name()),
                    |key| format!("keybindings.{key} ('{}')", existing.name()),
                );
                let recovery = if existing.config_key().is_some() {
                    "rebind or disable that action in the same [keybindings] table, or choose a different chord"
                } else {
                    "choose a different chord"
                };
                issues.push(KeybindingOverrideIssue {
                    key: requested_override.key.clone(),
                    message: format!(
                        "{} is already bound to {owner}; {recovery}",
                        chord.display()
                    ),
                });
            }
        }

        if !issues.is_empty() {
            return Err(issues);
        }

        for requested_override in parsed {
            if let Some(chord) = requested_override.chord {
                candidate.bindings.insert(chord, requested_override.action);
            }
        }
        *self = candidate;
        Ok(())
    }

    pub(crate) fn lookup(&self, chord: &Chord) -> Option<Action> {
        self.bindings.get(chord).copied()
    }

    pub(crate) fn binding_display(&self, action: &Action) -> String {
        let chords: Vec<_> = self
            .bindings
            .iter()
            .filter(|(_, a)| *a == action)
            .map(|(k, _)| k.display())
            .collect();
        chords.join(", ")
    }

    /// Compact menu hints reflect only the current map, never default fallbacks.
    pub(crate) fn menu_binding_display(&self, action: &Action) -> String {
        let mut chords: Vec<_> = self
            .bindings
            .iter()
            .filter(|(_, bound)| *bound == action)
            .map(|(chord, _)| chord.display())
            .collect();
        chords.sort();
        chords.dedup();
        let more = chords.len() > 3;
        chords.truncate(3);
        let mut label = chords.join(" / ");
        if more {
            label.push_str(" / …");
        }
        let mut chars = label.chars();
        let mut bounded: String = chars.by_ref().take(96).collect();
        if chars.next().is_some() {
            bounded.push('…');
        }
        bounded
    }

    pub(crate) fn all_bound_actions(&self) -> Vec<(Action, String)> {
        let mut result = Vec::new();
        for action in Action::all_actions() {
            // `open_ai_panel` remains dispatchable from legacy configuration,
            // but the palette presents one unambiguous, canonical AI action.
            if action == Action::OpenAiPanel {
                continue;
            }
            let display = self.binding_display(&action);
            result.push((action, display));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wallpaper_animation_is_discoverable_and_only_explicitly_bound() {
        let action = Action::ToggleWallpaperAnimation;
        assert_eq!(
            Action::from_config_key("toggle_wallpaper_animation"),
            Some(action)
        );
        let defaults = KeybindingMap::from_defaults();
        assert!(defaults.binding_display(&action).is_empty());
        let mut custom = defaults;
        let table = "toggle_wallpaper_animation = 'Alt+F8'"
            .parse::<toml::Table>()
            .unwrap();
        custom.apply_user_overrides(&table).unwrap();
        assert_eq!(
            custom.lookup(&jterm_core::keybindings::parse("Alt+F8").unwrap()),
            Some(action)
        );
    }

    #[test]
    fn eva_palette_titles_keep_existing_action_identity() {
        use jterm_core::keybindings::EvaAction;
        for (action, shared, key) in [
            (Action::AskEva, EvaAction::Ask, "ask_eva"),
            (
                Action::ExplainWithEva,
                EvaAction::ExplainSelection,
                "explain_with_eva",
            ),
            (
                Action::ShowEvaNeedsYou,
                EvaAction::NeedsYou,
                "show_eva_needs_you",
            ),
            (
                Action::PauseEvaCloud,
                EvaAction::PauseCloud,
                "pause_eva_cloud",
            ),
        ] {
            assert_eq!(action.name(), shared.title());
            assert_eq!(action.config_key(), Some(key));
            assert_eq!(Action::from_config_key(key), Some(action));
            assert!(Action::all_actions().contains(&action));
        }
    }

    #[test]
    fn quick_select_is_remappable_without_stealing_ctrl_space() {
        let map = KeybindingMap::from_defaults();
        let launch = jterm_core::keybindings::parse("Ctrl+Shift+Space").unwrap();
        assert_eq!(map.lookup(&launch), Some(Action::QuickSelect));
        assert_eq!(
            map.lookup(&jterm_core::keybindings::parse("Ctrl+Space").unwrap()),
            None
        );
        for name in ["quick_select", "edit:quick_select"] {
            let overrides = format!("'{name}' = 'F10'").parse::<toml::Table>().unwrap();
            let custom = KeybindingMap::from_user_overrides(&overrides).unwrap();
            assert_eq!(custom.lookup(&launch), None);
            assert_eq!(
                custom.lookup(&jterm_core::keybindings::parse("F10").unwrap()),
                Some(Action::QuickSelect)
            );
        }
    }

    #[test]
    fn inspection_is_discoverable_bindable_and_has_no_default_chord() {
        let action = Action::InspectAsciiOrganism;
        let defaults = KeybindingMap::from_defaults();
        assert!(Action::all_actions().contains(&action));
        assert!(defaults
            .all_bound_actions()
            .iter()
            .any(|(candidate, _)| *candidate == action));
        assert!(defaults.binding_display(&action).is_empty());
        assert_eq!(
            Action::from_config_key("inspect_ascii_organism"),
            Some(action)
        );
        let overrides = "inspect_ascii_organism = 'F10'"
            .parse::<toml::Table>()
            .unwrap();
        let customized = KeybindingMap::from_user_overrides(&overrides).unwrap();
        assert_eq!(
            customized.lookup(&jterm_core::keybindings::parse("F10").unwrap()),
            Some(action)
        );
    }

    #[test]
    fn selected_output_actions_are_discoverable_bindable_and_do_not_reserve_keys() {
        let defaults = KeybindingMap::from_defaults();
        for (action, key, alias) in [
            (
                Action::CollapseSelectedBlocks,
                "collapse_selected_blocks",
                "block:collapse_selected",
            ),
            (
                Action::ExpandSelectedBlocks,
                "expand_selected_blocks",
                "block:expand_selected",
            ),
        ] {
            assert_eq!(Action::from_config_key(key), Some(action));
            assert_eq!(Action::from_config_key(alias), Some(action));
            assert!(Action::all_actions().contains(&action));
            assert!(defaults.binding_display(&action).is_empty());
            for name in [key, alias] {
                let table = format!("'{name}' = 'F8'").parse::<toml::Table>().unwrap();
                let customized = KeybindingMap::from_user_overrides(&table).unwrap();
                assert_eq!(customized.lookup(&parse("F8").unwrap()), Some(action));
            }
        }
    }

    #[test]
    fn live_hello_is_discoverable_and_has_no_default_shortcut() {
        assert!(super::Action::all_actions().contains(&super::Action::AsciiOrganismHello));
        assert_eq!(
            super::Action::AsciiOrganismHello.config_key(),
            Some("ascii_organism_hello")
        );
        assert_eq!(
            super::Action::AsciiOrganismHello.name(),
            "Say hello to ASCII organism"
        );
        let defaults = super::KeybindingMap::from_defaults();
        assert!(defaults
            .binding_display(&super::Action::AsciiOrganismHello)
            .is_empty());
        assert!(defaults
            .all_bound_actions()
            .iter()
            .any(|(action, _)| *action == super::Action::AsciiOrganismHello));
        let overrides = "ascii_organism_hello = 'F10'"
            .parse::<toml::Table>()
            .unwrap();
        let customized = super::KeybindingMap::from_user_overrides(&overrides).unwrap();
        assert_eq!(
            customized.lookup(&jterm_core::keybindings::parse("F10").unwrap()),
            Some(super::Action::AsciiOrganismHello)
        );
    }

    use super::*;

    #[test]
    fn explicit_tab_actions_have_independent_bindings() {
        let actions = Action::all_actions();
        let defaults = KeybindingMap::from_defaults();
        let mut overrides = toml::Table::new();
        for (index, (action, key)) in [
            (Action::NewShellTab, "new_shell_tab"),
            (Action::NewBlockTab, "new_block_tab"),
            (Action::NewUnifiedTab, "new_unified_tab"),
            (Action::NewChatTab, "new_chat_tab"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(actions[index + 1], action);
            assert_eq!(action.config_key(), Some(key));
            assert!(!defaults.bindings.values().any(|bound| *bound == action));
            let chord = format!("Ctrl+Alt+F{}", index + 1);
            overrides.insert(key.into(), toml::Value::String(chord));
        }
        let bound = KeybindingMap::from_user_overrides(&overrides).unwrap();
        assert_eq!(
            bound.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::NewTab)
        );
        for (index, action) in actions[1..5].iter().enumerate() {
            assert_eq!(
                bound.lookup(&parse(&format!("Ctrl+Alt+F{}", index + 1)).unwrap()),
                Some(*action)
            );
        }
    }
    use jterm_core::keybindings::{CommonAction, ParseError, DEFAULT_CHORDS};

    #[test]
    fn parse_trims_whitespace() {
        let chord = parse(" Ctrl + Shift + P ").expect("valid");
        assert!(chord.mods.ctrl);
        assert!(chord.mods.shift);
        assert_eq!(chord.key, KeySym::Char('p'));
    }

    #[test]
    fn parse_empty_string_is_error() {
        assert_eq!(parse("   "), Err(ParseError::Empty));
    }

    #[test]
    fn parse_allows_lowercase_and_aliased_modifiers() {
        let chord = parse("ctrl+p").expect("valid");
        assert!(chord.mods.ctrl);
        assert_eq!(chord.key, KeySym::Char('p'));
        // The shared grammar deliberately widens what anvil alone used
        // to accept: control/option style aliases parse too now.
        assert_eq!(parse("control+p"), Ok(chord));
        assert_eq!(parse("option+left"), parse("alt+left"));
    }

    #[test]
    fn equal_key_alias_parses_and_displays_canonically() {
        let symbol = parse("Ctrl+=").expect("symbol form is valid");
        let named = parse("Ctrl+equal").expect("named form is valid");
        assert_eq!(symbol, named);
        assert_eq!(symbol.key, KeySym::Char('='));
        assert_eq!(symbol.display(), "Ctrl+=");
    }

    /// The display strings the palette and dialogs show must not change
    /// shape across the core migration (modifier order Ctrl+Shift+Alt,
    /// Return spelled "Enter"). One deliberate exception: backslash now
    /// displays as the literal `\` (the family decision) where the old
    /// code showed the word "backslash".
    #[test]
    fn display_matches_the_legacy_anvil_format() {
        for (input, want) in [
            ("Ctrl+Shift+T", "Ctrl+Shift+T"),
            ("Ctrl+equal", "Ctrl+="),
            ("Ctrl+minus", "Ctrl+-"),
            ("Ctrl+Alt+Shift+Left", "Ctrl+Shift+Alt+Left"),
            ("Ctrl+Enter", "Ctrl+Enter"),
            ("Ctrl+Shift+!", "Ctrl+Shift+!"),
            ("Ctrl+PageUp", "Ctrl+PageUp"),
            ("Ctrl+backslash", "Ctrl+\\"),
            ("F12", "F12"),
        ] {
            assert_eq!(parse(input).unwrap().display(), want, "{input}");
        }
    }

    #[test]
    fn gdk_edge_folds_iso_left_tab_and_lowercases_letters() {
        let ctrl_shift = ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK;
        assert_eq!(
            chord_from_gdk(Key::ISO_Left_Tab, ctrl_shift),
            Some(parse("ctrl+shift+tab").unwrap())
        );
        assert_eq!(
            chord_from_gdk(Key::T, ctrl_shift),
            Some(parse("ctrl+shift+t").unwrap())
        );
    }

    #[test]
    fn gdk_edge_maps_named_function_symbol_and_digit_keys() {
        let ctrl = ModifierType::CONTROL_MASK;
        let cases = [
            (Key::Return, ModifierType::empty(), "enter"),
            (Key::space, ctrl, "ctrl+space"),
            (Key::Page_Up, ctrl, "ctrl+pageup"),
            (Key::F12, ModifierType::empty(), "f12"),
            (Key::backslash, ctrl, "ctrl+backslash"),
            (Key::equal, ctrl, "ctrl+="),
            (Key::exclam, ctrl_shift(), "ctrl+shift+!"),
            (Key::_1, ctrl, "ctrl+1"),
        ];
        for (keyval, state, chord_str) in cases {
            assert_eq!(
                chord_from_gdk(keyval, state),
                Some(parse(chord_str).unwrap()),
                "{chord_str}"
            );
        }
    }

    fn ctrl_shift() -> ModifierType {
        ModifierType::CONTROL_MASK | ModifierType::SHIFT_MASK
    }

    #[test]
    fn gdk_edge_excludes_numpad_keysyms_and_bare_modifiers() {
        // Numpad folding is NOT done at this edge: KP_1, KP_Enter, and
        // friends were unmatchable before the migration and must stay so.
        for keyval in [
            Key::KP_1,
            Key::KP_0,
            Key::KP_Enter,
            Key::KP_Add,
            Key::Control_L,
        ] {
            assert_eq!(
                chord_from_gdk(keyval, ModifierType::CONTROL_MASK),
                None,
                "{keyval:?}"
            );
        }
    }

    #[test]
    fn gdk_edge_ignores_super_and_lock_modifier_state() {
        // Only Ctrl/Shift/Alt are extracted, as before the migration: a
        // chord still fires with Super or a lock modifier held.
        let plain = chord_from_gdk(Key::c, ctrl_shift());
        let noisy = chord_from_gdk(
            Key::c,
            ctrl_shift() | ModifierType::SUPER_MASK | ModifierType::LOCK_MASK,
        );
        assert_eq!(plain, noisy);
        assert_eq!(plain, Some(parse("ctrl+shift+c").unwrap()));
    }

    /// The cross-app ergonomic contract: every family default chord maps
    /// onto an anvil action, and `from_defaults` must bind exactly that
    /// chord to it. `ctrl+shift+a` (SelectAllBlocks here) is deliberately
    /// absent from the shared table — see DEFAULT_CHORDS' exclusion list.
    #[test]
    fn common_default_chord_table_is_honored() {
        fn local_action(common: CommonAction) -> Action {
            match common {
                CommonAction::NewTab => Action::NewTab,
                CommonAction::ClosePaneOrTab => Action::ClosePaneOrTab,
                CommonAction::Copy => Action::Copy,
                CommonAction::Paste => Action::Paste,
                CommonAction::NextTab => Action::NextTab,
                CommonAction::PrevTab => Action::PrevTab,
                // anvil binds the ctrl+page pair to the same tab cycling
                // actions as ctrl+tab / ctrl+shift+tab.
                CommonAction::NextTabPage => Action::NextTab,
                CommonAction::PrevTabPage => Action::PrevTab,
                CommonAction::QuickSwitch(n) => Action::QuickSwitchTab(n - 1),
                CommonAction::LastTab => Action::QuickSwitchTab(9),
                CommonAction::FontIncrease => Action::FontIncrease,
                CommonAction::FontDecrease => Action::FontDecrease,
                CommonAction::FontReset => Action::FontReset,
                CommonAction::Search => Action::ToggleSearch,
                CommonAction::CommandPalette => Action::ToggleCommandPalette,
                CommonAction::Settings => Action::ToggleSettings,
                CommonAction::Sidebar => Action::ToggleSidebar,
                CommonAction::DebugPanel => Action::ToggleDebugDashboard,
                CommonAction::ScrollUp => Action::ScrollUp,
                CommonAction::ScrollDown => Action::ScrollDown,
                CommonAction::PaneFocusLeft => Action::FocusPaneLeft,
                CommonAction::PaneFocusRight => Action::FocusPaneRight,
                CommonAction::PaneFocusUp => Action::FocusPaneUp,
                CommonAction::PaneFocusDown => Action::FocusPaneDown,
                CommonAction::PaneResizeLeft => Action::ResizePaneLeft,
                CommonAction::PaneResizeRight => Action::ResizePaneRight,
                CommonAction::PaneResizeUp => Action::ResizePaneUp,
                CommonAction::PaneResizeDown => Action::ResizePaneDown,
                CommonAction::SplitSideBySide => Action::SplitHorizontal,
                CommonAction::SplitStacked => Action::SplitVertical,
                CommonAction::PaneZoom => Action::TogglePaneZoom,
            }
        }

        let map = KeybindingMap::from_defaults();
        for (common, chord_str) in DEFAULT_CHORDS {
            let chord = parse(chord_str).expect("contract chords parse");
            assert_eq!(
                map.lookup(&chord),
                Some(local_action(*common)),
                "family contract: {chord_str} must be bound to {common:?}"
            );
        }
    }

    #[test]
    fn string_unbind_tokens_remove_a_binding() {
        // "unbind" is new with the shared core; empty/none/disabled were
        // already honored before the migration.
        for token in ["unbind", "none", "disabled", ""] {
            let mut map = KeybindingMap::from_defaults();
            let sidebar = parse("ctrl+backslash").unwrap();
            assert_eq!(map.lookup(&sidebar), Some(Action::ToggleSidebar));
            let table = format!("toggle_sidebar = '{token}'")
                .parse::<toml::Table>()
                .unwrap();
            map.apply_user_overrides(&table).unwrap();
            assert_eq!(map.lookup(&sidebar), None, "token {token:?}");
        }
    }

    #[test]
    fn invalid_override_keeps_default_binding() {
        let mut map = KeybindingMap::from_defaults();
        let original = parse("Ctrl+Shift+T").unwrap();
        let table = "new_tab = 'Ctrl+NoSuchModifier+T'"
            .parse::<toml::Table>()
            .unwrap();
        let issues = map.apply_user_overrides(&table).unwrap_err();
        assert!(issues.iter().any(|issue| issue.key == "new_tab"));
        assert_eq!(map.lookup(&original), Some(Action::NewTab));
    }

    #[test]
    fn conflicting_override_keeps_both_defaults() {
        let mut map = KeybindingMap::from_defaults();
        let new_tab = parse("Ctrl+Shift+T").unwrap();
        let paste = parse("Ctrl+Shift+V").unwrap();
        let table = "new_tab = 'Ctrl+Shift+V'".parse::<toml::Table>().unwrap();
        let issues = map.apply_user_overrides(&table).unwrap_err();
        assert!(issues.iter().any(|issue| {
            issue.key == "new_tab"
                && issue.message.contains("keybindings.paste")
                && issue.message.contains("rebind or disable")
        }));
        assert_eq!(map.lookup(&new_tab), Some(Action::NewTab));
        assert_eq!(map.lookup(&paste), Some(Action::Paste));
    }

    #[test]
    fn override_cannot_steal_unchanged_default_and_is_atomic() {
        let mut map = KeybindingMap::from_defaults();
        let new_tab = parse("Ctrl+Shift+T").unwrap();
        let font_increase = parse("Ctrl+=").unwrap();
        let table = "font_increase = 'Ctrl+Shift+T'"
            .parse::<toml::Table>()
            .unwrap();

        let issues = map.apply_user_overrides(&table).unwrap_err();

        assert!(issues.iter().any(|issue| {
            issue.key == "font_increase"
                && issue.message.contains("keybindings.new_tab")
                && issue.message.contains("rebind or disable")
        }));
        assert_eq!(map.lookup(&new_tab), Some(Action::NewTab));
        assert_eq!(map.lookup(&font_increase), Some(Action::FontIncrease));
    }

    #[test]
    fn atomic_override_permits_swaps_and_explicit_reassignments() {
        let swapped = r#"
new_tab = "Ctrl+Shift+W"
close_pane_or_tab = "Ctrl+Shift+T"
"#
        .parse::<toml::Table>()
        .unwrap();
        let swapped_map = KeybindingMap::from_user_overrides(&swapped).unwrap();
        assert_eq!(
            swapped_map.lookup(&parse("Ctrl+Shift+W").unwrap()),
            Some(Action::NewTab)
        );
        assert_eq!(
            swapped_map.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::ClosePaneOrTab)
        );

        let reassigned = r#"
new_tab = false
font_increase = "Ctrl+Shift+T"
"#
        .parse::<toml::Table>()
        .unwrap();
        let reassigned_map = KeybindingMap::from_user_overrides(&reassigned).unwrap();
        assert_eq!(
            reassigned_map.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::FontIncrease)
        );
        assert_eq!(
            reassigned_map.lookup(&parse("Ctrl+=").unwrap()),
            None,
            "an explicit override replaces all defaults for that action"
        );
    }

    #[test]
    fn nonconflicting_override_builds_complete_effective_map() {
        let table = "font_increase = 'F10'".parse::<toml::Table>().unwrap();
        let map = KeybindingMap::from_user_overrides(&table).unwrap();

        assert_eq!(
            map.lookup(&parse("F10").unwrap()),
            Some(Action::FontIncrease)
        );
        assert_eq!(map.lookup(&parse("Ctrl+=").unwrap()), None);
        assert_eq!(
            map.lookup(&parse("Ctrl+Shift+T").unwrap()),
            Some(Action::NewTab)
        );
    }

    #[test]
    fn duplicate_aliases_for_one_action_are_flagged_and_atomic() {
        // anvil's canonical key and Forge's spelling both resolve to the same
        // action; configuring both must be an error, not a silent last-win.
        let mut map = KeybindingMap::from_defaults();
        let table = r#"
open_history_palette = "F9"
history_palette = "F10"
"#
        .parse::<toml::Table>()
        .unwrap();

        let issues = map.apply_user_overrides(&table).unwrap_err();

        assert_eq!(issues.len(), 1);
        assert!(issues[0].message.contains("duplicates keybindings."));
        assert_eq!(
            map.lookup(&parse("Ctrl+Shift+H").unwrap()),
            Some(Action::OpenHistoryPalette)
        );
        assert_eq!(map.lookup(&parse("F9").unwrap()), None);
        assert_eq!(map.lookup(&parse("F10").unwrap()), None);
    }

    #[test]
    fn warp_block_action_defaults_are_not_shadowed() {
        let map = KeybindingMap::from_defaults();
        let cases = [
            ("Ctrl+Shift+A", Action::SelectAllBlocks),
            ("Ctrl+Shift+I", Action::ReinputSelectedCommands),
            ("Ctrl+Shift+K", Action::ClearBlocks),
        ];
        for (binding, expected) in cases {
            let combo = parse(binding).expect("valid built-in binding");
            assert_eq!(map.lookup(&combo), Some(expected), "{binding}");
        }
    }

    #[test]
    fn unified_default_binding_matrix_is_stable() {
        let map = KeybindingMap::from_defaults();
        let cases = [
            ("Ctrl+Shift+T", Action::NewTab),
            ("Ctrl+Shift+W", Action::ClosePaneOrTab),
            ("Ctrl+Shift+C", Action::Copy),
            ("Ctrl+Shift+Space", Action::QuickSelect),
            ("Ctrl+Shift+V", Action::Paste),
            ("Shift+Insert", Action::Paste),
            ("Ctrl+=", Action::FontIncrease),
            ("Ctrl+minus", Action::FontDecrease),
            ("Ctrl+0", Action::FontReset),
            ("Ctrl+Alt+=", Action::OpacityIncrease),
            ("Ctrl+Alt+minus", Action::OpacityDecrease),
            ("Ctrl+Shift+F", Action::ToggleSearch),
            ("Ctrl+Shift+P", Action::ToggleCommandPalette),
            ("Ctrl+Alt+I", Action::OpenVim9Ide),
            ("Ctrl+Shift+H", Action::OpenHistoryPalette),
            ("Ctrl+Shift+O", Action::ToggleSettings),
            ("Ctrl+Shift+R", Action::ReloadConfig),
            ("Ctrl+backslash", Action::ToggleSidebar),
            ("Ctrl+Shift+L", Action::FilterTabs),
            ("Ctrl+Shift+X", Action::JumpToNextFailed),
            ("Ctrl+Shift+N", Action::ClearBlockFilter),
            ("Ctrl+Shift+A", Action::SelectAllBlocks),
            ("Ctrl+Shift+K", Action::ClearBlocks),
            ("Ctrl+Shift+I", Action::ReinputSelectedCommands),
            ("Ctrl+Shift+E", Action::SplitHorizontal),
            ("Ctrl+Shift+D", Action::SplitVertical),
            ("Ctrl+Shift+Tab", Action::PrevTab),
            ("Ctrl+Tab", Action::NextTab),
            ("Ctrl+Alt+P", Action::SwitchToLastUsedTab),
            ("Ctrl+Up", Action::ScrollUp),
            ("Ctrl+Down", Action::ScrollDown),
            ("Ctrl+PageUp", Action::PrevTab),
            ("Ctrl+PageDown", Action::NextTab),
            ("Ctrl+Shift+S", Action::ShowRemotePicker),
            ("Ctrl+Alt+Shift+Left", Action::ResizePaneLeft),
            ("Ctrl+Alt+Shift+Right", Action::ResizePaneRight),
            ("Ctrl+Alt+Shift+Up", Action::ResizePaneUp),
            ("Ctrl+Alt+Shift+Down", Action::ResizePaneDown),
            ("Ctrl+Alt+B", Action::ToggleTabPlacement),
            ("Ctrl+Shift+Z", Action::TogglePaneZoom),
            ("Ctrl+Shift+!", Action::MovePaneToNewTab),
            ("F12", Action::ToggleDebugDashboard),
            ("Ctrl+Alt+Left", Action::FocusPaneLeft),
            ("Ctrl+Alt+Right", Action::FocusPaneRight),
            ("Ctrl+Alt+Up", Action::FocusPaneUp),
            ("Ctrl+Alt+Down", Action::FocusPaneDown),
            ("Ctrl+Alt+H", Action::FocusPaneLeft),
            ("Ctrl+Alt+J", Action::FocusPaneDown),
            ("Ctrl+Alt+K", Action::FocusPaneUp),
            ("Ctrl+Alt+L", Action::FocusPaneRight),
            ("Ctrl+Alt+Shift+H", Action::ResizePaneLeft),
            ("Ctrl+Alt+Shift+J", Action::ResizePaneDown),
            ("Ctrl+Alt+Shift+K", Action::ResizePaneUp),
            ("Ctrl+Alt+Shift+L", Action::ResizePaneRight),
            ("Ctrl+Shift+Alt+A", Action::ToggleAiPanel),
            ("Ctrl+Shift+Q", Action::AskAiAboutSelectedBlock),
            ("Ctrl+Shift+M", Action::OpenWorkflows),
            ("Ctrl+Alt+G", Action::OpenAgent),
            ("Ctrl+Alt+Shift+G", Action::OpenAgentSessions),
            ("Ctrl+Alt+Shift+T", Action::ToggleTasksPanel),
            ("Ctrl+Shift+G", Action::CrossBlockSearch),
        ];

        for (binding, expected) in cases {
            let combo = parse(binding).expect("valid default binding");
            assert_eq!(map.lookup(&combo), Some(expected), "{binding}");
        }
        for digit in 1..=8u8 {
            let binding = format!("Ctrl+{digit}");
            let combo = parse(&binding).expect("valid tab digit binding");
            assert_eq!(
                map.lookup(&combo),
                Some(Action::QuickSwitchTab(digit - 1)),
                "{binding}"
            );
        }
        let last = parse("Ctrl+9").expect("valid last-tab binding");
        assert_eq!(map.lookup(&last), Some(Action::QuickSwitchTab(9)));

        assert_eq!(
            map.bindings.len(),
            cases.len() + 9,
            "unexpected or duplicate default binding"
        );
    }

    #[test]
    fn last_used_tab_yields_to_existing_bindings_and_can_be_remapped() {
        let chord = parse("Ctrl+Alt+P").unwrap();
        let load =
            |text: &str| KeybindingMap::from_user_overrides(&text.parse::<toml::Table>().unwrap());
        let map = load(r#"open_palette = "Ctrl+Alt+P""#).unwrap();
        assert_eq!(map.lookup(&chord), Some(Action::OpenPalette));
        assert!(map
            .all_bound_actions()
            .iter()
            .any(|(action, hint)| *action == Action::SwitchToLastUsedTab && hint.is_empty()));
        assert_eq!(load(r#"copy = "Ctrl+P""#).unwrap().lookup(&chord), None);
        assert_eq!(
            load("switch_to_last_used_tab = false")
                .unwrap()
                .lookup(&chord),
            None
        );
        let custom = load(r#"switch_to_last_used_tab = "F8""#).unwrap();
        assert_eq!(custom.lookup(&chord), None);
        assert_eq!(
            custom.lookup(&parse("F8").unwrap()),
            Some(Action::SwitchToLastUsedTab)
        );
        assert!(
            load("open_palette = 'Ctrl+Alt+P'\nswitch_to_last_used_tab = 'Ctrl+Alt+P'").is_err()
        );
    }

    #[test]
    fn shell_and_context_reserved_chords_have_no_global_default() {
        let map = KeybindingMap::from_defaults();
        for binding in [
            "Ctrl+R",
            "Ctrl+P",
            "Ctrl+comma",
            "Ctrl+period",
            "Ctrl+Shift+PageUp",
            "Ctrl+Shift+PageDown",
            "Ctrl+Shift+Left",
            "Ctrl+Shift+Right",
            "Ctrl+Shift+Y",
            "Ctrl+Shift++",
            "Ctrl+Shift+J",
        ] {
            let combo = parse(binding).expect("valid reserved binding");
            assert_eq!(map.lookup(&combo), None, "{binding} must stay unbound");
        }
        assert!(map
            .binding_display(&Action::CyclePaneFocusForward)
            .is_empty());
        assert!(map
            .binding_display(&Action::CyclePaneFocusBackward)
            .is_empty());
        assert!(map.binding_display(&Action::FilterFailedBlocks).is_empty());
        assert!(map.binding_display(&Action::FilterSlowBlocks).is_empty());
        assert!(map.binding_display(&Action::FilterPinnedBlocks).is_empty());
        assert!(map.binding_display(&Action::JumpToPrevPinned).is_empty());
        assert!(map.binding_display(&Action::JumpToNextPinned).is_empty());
        assert!(map.binding_display(&Action::JumpToPrevFailed).is_empty());
        assert!(map.binding_display(&Action::UndoClearBlocks).is_empty());
        assert!(map
            .binding_display(&Action::DeleteSelectedBlocks)
            .is_empty());
        assert!(map.binding_display(&Action::CollapseAllBlocks).is_empty());
        assert!(map.binding_display(&Action::ExpandAllBlocks).is_empty());
        assert!(map
            .binding_display(&Action::ToggleBlockCollapsed)
            .is_empty());
        assert!(map
            .binding_display(&Action::ExportSessionMarkdown)
            .is_empty());
        assert!(map.binding_display(&Action::ExportSessionJson).is_empty());
    }

    #[test]
    fn collapse_actions_are_palette_only_but_bindable() {
        // Folding is a triage gesture, not a hot key: reachable from the
        // palette and bindable in TOML, like undo-clear and the failed-block
        // jumps.
        let mut map = KeybindingMap::from_defaults();
        for action in [
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::ToggleBlockCollapsed,
        ] {
            assert!(map.binding_display(&action).is_empty());
        }

        let table = r#"
collapse_all_blocks = "F8"
expand_all_blocks = "F9"
toggle_block_collapsed = "F10"
"#
        .parse::<toml::Table>()
        .unwrap();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("F8").unwrap()),
            Some(Action::CollapseAllBlocks)
        );
        assert_eq!(
            map.lookup(&parse("F9").unwrap()),
            Some(Action::ExpandAllBlocks)
        );
        assert_eq!(
            map.lookup(&parse("F10").unwrap()),
            Some(Action::ToggleBlockCollapsed)
        );
    }

    #[test]
    fn unified_navigation_is_opt_in_and_keeps_shell_line_scroll_defaults() {
        let mut map = KeybindingMap::from_defaults();
        let bindings = [
            (Action::PreviousCommand, "previous_command", "F5"),
            (Action::NextCommand, "next_command", "F6"),
            (Action::ReturnToLive, "return_to_live", "F7"),
            (Action::CopyCurrentCommand, "copy_current_command", "F8"),
            (Action::CompareCommandOutput, "compare_command_output", "F9"),
        ];
        let before_up = map.lookup(&parse("Ctrl+Up").unwrap());
        let before_down = map.lookup(&parse("Ctrl+Down").unwrap());
        let mut table = toml::Table::new();
        for (action, key, chord) in &bindings {
            assert!(Action::all_actions().contains(action));
            assert!(map.binding_display(action).is_empty());
            table.insert((*key).into(), toml::Value::String((*chord).into()));
        }
        map.apply_user_overrides(&table).unwrap();
        for (action, _, chord) in bindings {
            assert_eq!(map.lookup(&parse(chord).unwrap()), Some(action));
        }
        assert_eq!(map.lookup(&parse("Ctrl+Up").unwrap()), before_up);
        assert_eq!(map.lookup(&parse("Ctrl+Down").unwrap()), before_down);
    }

    #[test]
    fn delete_selected_blocks_is_palette_only_by_default_but_bindable() {
        let mut map = KeybindingMap::from_defaults();
        assert!(map
            .binding_display(&Action::DeleteSelectedBlocks)
            .is_empty());
        assert!(map
            .all_bound_actions()
            .iter()
            .any(|(action, _)| *action == Action::DeleteSelectedBlocks));
        let table = r#"delete_selected_blocks = "F7""#.parse::<toml::Table>().unwrap();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("F7").unwrap()),
            Some(Action::DeleteSelectedBlocks)
        );
    }

    #[test]
    fn ai_panel_parser_and_dispatch_contract_keeps_legacy_open_distinct() {
        let default = parse("Ctrl+Alt+Shift+A").unwrap();
        let mut map = KeybindingMap::from_defaults();
        assert_eq!(map.lookup(&default), Some(Action::ToggleAiPanel));
        // Family contract: the AI chat panel is Ctrl+Shift+Alt+A everywhere,
        // and every app must SPELL it the way `Chord::display` does, or the
        // same chord reads as two different shortcuts across the docs.
        assert_eq!(default.display(), "Ctrl+Shift+Alt+A");
        assert_eq!(parse("Ctrl+Shift+Alt+A").unwrap(), default);

        let table = "open_ai_panel = 'F5'".parse::<toml::Table>().unwrap();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(map.lookup(&parse("F5").unwrap()), Some(Action::OpenAiPanel));

        assert_eq!(
            Action::ToggleAiPanel.ai_panel_target_visibility(false),
            Some(true)
        );
        assert_eq!(
            Action::ToggleAiPanel.ai_panel_target_visibility(true),
            Some(false)
        );
        assert_eq!(
            Action::OpenAiPanel.ai_panel_target_visibility(false),
            Some(true)
        );
        assert_eq!(
            Action::OpenAiPanel.ai_panel_target_visibility(true),
            Some(true)
        );

        let palette_actions = map.all_bound_actions();
        assert!(palette_actions
            .iter()
            .any(|(action, _)| *action == Action::ToggleAiPanel));
        assert!(palette_actions
            .iter()
            .all(|(action, _)| *action != Action::OpenAiPanel));
    }

    #[test]
    fn indexed_remote_actions_share_the_forge_config_contract() {
        let actions = Action::all_actions();
        for index in 0..9u8 {
            let action = Action::ConnectRemote(index);
            let expected = format!("connect_remote_{}", index + 1);
            assert_eq!(action.config_key(), Some(expected.as_str()));
            assert!(actions.contains(&action));
        }
        assert_eq!(Action::ConnectRemote(9).config_key(), None);

        let mut table = toml::Table::new();
        table.insert("connect_remote_1".into(), toml::Value::String("F4".into()));
        let mut map = KeybindingMap::from_defaults();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("F4").unwrap()),
            Some(Action::ConnectRemote(0))
        );
    }

    #[test]
    fn pane_equalize_and_swap_are_palette_only_by_default_but_bindable() {
        // Ember ships PaneEqualize without a chord, and frost's PaneSwap chord
        // (Ctrl+Shift+X) already belongs to JumpToNextFailed here, so both
        // actions ship unbound while remaining configurable.
        let map = KeybindingMap::from_defaults();
        assert!(map.binding_display(&Action::EqualizePanes).is_empty());
        assert!(map.binding_display(&Action::SwapPanes).is_empty());
        let palette_actions = map.all_bound_actions();
        assert!(palette_actions
            .iter()
            .any(|(action, _)| *action == Action::EqualizePanes));
        assert!(palette_actions
            .iter()
            .any(|(action, _)| *action == Action::SwapPanes));

        let mut table = toml::Table::new();
        table.insert(
            "equalize_panes".into(),
            toml::Value::String("Ctrl+Alt+E".into()),
        );
        table.insert(
            "swap_panes".into(),
            toml::Value::String("Ctrl+Alt+X".into()),
        );
        let mut map = KeybindingMap::from_defaults();
        map.apply_user_overrides(&table).unwrap();
        assert_eq!(
            map.lookup(&parse("Ctrl+Alt+E").unwrap()),
            Some(Action::EqualizePanes)
        );
        assert_eq!(
            map.lookup(&parse("Ctrl+Alt+X").unwrap()),
            Some(Action::SwapPanes)
        );
    }

    #[test]
    fn vte_companion_presentation_actions_are_palette_only() {
        let bindings = KeybindingMap::from_defaults();
        let actions = Action::all_actions();
        for action in [Action::ExpandVteCompanion, Action::CollapseVteCompanion] {
            assert_eq!(action.config_key(), None);
            assert!(bindings.binding_display(&action).is_empty());
            assert!(actions.contains(&action));
        }
    }
}

#[cfg(test)]
mod menu_hint_tests {
    use super::*;

    #[test]
    fn menu_bindings_are_current_sorted_bounded_and_optional() {
        let mut map = KeybindingMap::from_defaults();
        let mut overrides = toml::Table::new();
        overrides.insert("paste".into(), toml::Value::String("none".into()));
        map.apply_user_overrides(&overrides).unwrap();
        assert_eq!(map.menu_binding_display(&Action::Paste), "");
        for key in ["F9", "F6", "F8", "F7"] {
            map.bindings.insert(parse(key).unwrap(), Action::Paste);
        }
        assert_eq!(map.menu_binding_display(&Action::Paste), "F6 / F7 / F8 / …");
        overrides.insert("paste".into(), toml::Value::String("F10".into()));
        map.apply_user_overrides(&overrides).unwrap();
        assert_eq!(map.menu_binding_display(&Action::Paste), "F10");
        assert_eq!(map.lookup(&parse("F10").unwrap()), Some(Action::Paste));
        assert_eq!(map.lookup(&parse("F6").unwrap()), None);
    }
}
