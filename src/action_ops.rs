//! Keyboard action dispatch and live view controls.
//!
//! This is an inherent implementation of the existing Relm4 `AppModel`. The
//! extraction changes file ownership only; `Component::update` remains the single
//! application message loop.

use super::*;

pub(crate) fn hello_target_is_current(captured: Option<u64>, current: Option<u64>) -> bool {
    captured.is_some() && captured == current
}

impl AppModel {
    pub(crate) fn connect_picked_remote(
        &mut self,
        expected: &dialogs::remote_picker::CapturedRemoteProfile,
        sender: &ComponentSender<Self>,
    ) {
        if self.safe_mode {
            self.show_toast("Remote connections are disabled in safe mode.");
            return;
        }
        let host = expected.resolve(&self.config.borrow().remote_hosts);
        match host {
            Ok(host) => self.add_remote_tab(&host, sender),
            Err(message) => self.show_toast(message),
        }
    }

    pub(crate) fn set_font_scale_all(&mut self, scale: f64) {
        self.font_scale = scale;
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.terminal.emit(VteInput::SetFontScale(scale));
            }
        }
    }

    pub(crate) fn set_window_opacity(&mut self, opacity: f64) {
        self.window_opacity = opacity;
        self.window.set_opacity(opacity);
    }

    /// Hotkey feedback: show the current opacity as a percentage. Repeat
    /// presses update the toast in place rather than queueing one per step.
    fn show_opacity_toast(&self) {
        let message = format!("Opacity: {:.0}%", self.window_opacity * 100.0);
        self.show_live_toast(&self.opacity_toast, &message);
    }

    fn show_live_toast(&self, slot: &Rc<RefCell<Option<adw::Toast>>>, message: &str) {
        let current = slot.borrow().clone();
        if let Some(toast) = current {
            toast.set_title(message);
            // Re-adding the same visible toast restarts its timeout.
            self.toast_overlay.add_toast(toast);
            return;
        }
        let toast = adw::Toast::new("");
        toast.set_use_markup(false);
        toast.set_title(message);
        toast.set_timeout(2);
        let weak = Rc::downgrade(slot);
        toast.connect_dismissed(move |_| {
            if let Some(slot) = weak.upgrade() {
                slot.borrow_mut().take();
            }
        });
        *slot.borrow_mut() = Some(toast.clone());
        self.toast_overlay.add_toast(toast);
    }

    /// Hotkey / Ctrl+wheel feedback: show the current font scale as a
    /// percentage. Repeat presses update the toast in place, like opacity.
    pub(crate) fn show_font_toast(&self) {
        let message = font_scale_toast_title(self.font_scale);
        self.show_live_toast(&self.font_toast, &message);
    }

    fn workspace_find_view(&self) -> Option<(u64, std::rc::Weak<block_view::TermView>)> {
        let view = self
            .active_terminal()
            .and_then(TermCtl::term_view)
            .filter(|view| view.is_unified() && view.uses_shared_active_terminal())?;
        Some((self.active_pane_id()?, Rc::downgrade(&view)))
    }

    pub(crate) fn open_cli_tab(
        &mut self,
        action: Action,
        target: Option<u64>,
        sender: &ComponentSender<AppModel>,
    ) {
        if !hello_target_is_current(target, self.active_pane_id())
            || self.clipboard_terminal().is_none()
        {
            self.show_toast("The original terminal pane is no longer active. Nothing started.");
            return;
        }
        let child = self.tabs.get(self.active).and_then(|tab| {
            let pane = tab.panes.get(tab.active_pane)?;
            if self.workspace_stack.visible_child_name().as_deref() != Some("terminal")
                || tab.private_title
                || pane.cwd_external
                || tab.remote.as_ref().is_some_and(|r| r.pane_id == pane.id)
            {
                return None;
            }
            #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
            if let TermCtl::Shared(view) = &pane.terminal {
                return view.pane()?.runtime()?.child_pid();
            }
            Some(pane.probe.shell_pid.get())
        });
        match crate::cli_tab::prepare(action, self.safe_mode, child) {
            Ok((cwd, argv)) => self.add_explicit_tab(Some(cwd), Rc::new(argv), sender),
            Err(message) => self.show_toast(message),
        }
    }

    pub(crate) fn open_quick_select(&self, target: Option<u64>) {
        let Some(terminal) = self.clipboard_terminal().filter(|_| {
            target.is_some()
                && self.active_pane_id() == target
                && self.workspace_stack.visible_child_name().as_deref() == Some("terminal")
        }) else {
            self.show_toast("Open Quick Select in a visible terminal pane.");
            return;
        };
        let source = match terminal {
            TermCtl::Block(_) => terminal
                .term_view()
                .map(|view| quick_select_dialog::block(&view)),
            #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
            TermCtl::Shared(view) => view.pane().and_then(quick_select_dialog::screen),
            #[cfg(all(anvil_shared_terminal, not(target_os = "linux")))]
            TermCtl::Shared(_) => None,
            #[cfg(anvil_legacy_renderer)]
            TermCtl::Vte(_) => None,
        };
        if let Some(source) = source {
            quick_select_dialog::present(
                &self.window,
                &terminal.widget(),
                source,
                self.shortcuts.map.clone(),
            );
        } else {
            self.show_toast("Quick Select needs an attached terminal.");
        }
    }

    pub(crate) fn toggle_search(&mut self) {
        let action = if self.workspace_stack.visible_child_name().as_deref() == Some("terminal") {
            search::SearchMsg::Toggle
        } else {
            self.show_terminal_workspace();
            search::SearchMsg::Open(self.workspace_find_view())
        };
        self.search.emit(action);
    }

    fn ai_panel_contains_focus(&self) -> bool {
        self.ai_panel.widget().is_visible()
            && gtk::prelude::RootExt::focus(&self.window).is_some_and(|focus| {
                widget_is_within(focus, self.ai_panel.widget().upcast_ref::<gtk::Widget>())
            })
    }

    pub(crate) fn set_vte_companion_expanded(&self, pane_id: Option<u64>, expanded: bool) {
        if self.safe_mode
            || !self.config.borrow().ascii_organism_enabled
            || !hello_target_is_current(pane_id, self.active_pane_id())
            || !self.window_active
            || !self.window.is_active()
        {
            return;
        }
        let Some((tab_index, pane_index)) = pane_id.and_then(|id| self.find_pane(id)) else {
            return;
        };
        let tab = &self.tabs[tab_index];
        let pane = &tab.panes[pane_index];
        if pane.cwd_external
            || tab
                .remote
                .as_ref()
                .is_some_and(|remote| remote.pane_id == pane.id)
            || pane.mode != crate::config::TerminalMode::Vte
        {
            return;
        }
        // Clone out of the component model before native setters can reenter.
        // No second queued command may outlive this current-pane validation.
        #[cfg(not(anvil_legacy_renderer))]
        let _ = expanded;
        #[cfg(anvil_legacy_renderer)]
        if let Some(companion) = pane.terminal.vte_companion() {
            companion.set_expanded(expanded);
        }
    }

    pub(crate) fn greet_ascii_organism(&self, pane_id: Option<u64>) {
        if self.safe_mode {
            self.show_toast("ASCII organism is disabled in safe mode.");
            return;
        }
        let Some((tab_index, pane_index)) = pane_id.and_then(|id| self.find_pane(id)) else {
            self.show_toast("The original companion pane is no longer available.");
            return;
        };
        if !hello_target_is_current(pane_id, self.active_pane_id())
            || !self.window_active
            || !self.window.is_active()
        {
            self.show_toast("The original companion pane is not active.");
            return;
        }
        let tab = &self.tabs[tab_index];
        let pane = &tab.panes[pane_index];
        if pane.cwd_external
            || tab
                .remote
                .as_ref()
                .is_some_and(|remote| remote.pane_id == pane.id)
        {
            self.show_toast("Live hello is available only in a local companion pane.");
            return;
        }
        let Some(view) = pane.terminal.term_view() else {
            self.show_toast(crate::organism_ui::ORDINARY_HELLO_UNAVAILABLE);
            return;
        };
        if let Err(message) = self.organism_hub.say_hello(&view) {
            self.show_toast(message);
        }
    }

    pub(crate) fn inspect_ascii_organism(&self, pane_id: Option<u64>) {
        if self.safe_mode {
            self.show_toast("ASCII companion is unavailable in safe mode.");
            return;
        }
        if !self.config.borrow().ascii_organism_enabled {
            self.show_toast("ASCII companion is off. Enable it in Settings to begin.");
            return;
        }
        let Some((tab_index, pane_index)) = pane_id.and_then(|id| self.find_pane(id)) else {
            self.show_toast("The original companion pane is no longer available.");
            return;
        };
        if !hello_target_is_current(pane_id, self.active_pane_id()) {
            self.show_toast("The original companion pane is not active.");
            return;
        }
        let tab = &self.tabs[tab_index];
        let pane = &tab.panes[pane_index];
        if pane.cwd_external
            || tab
                .remote
                .as_ref()
                .is_some_and(|remote| remote.pane_id == pane.id)
        {
            self.show_toast("Companion inspection is available in a local pane.");
            return;
        }
        if let Some(view) = pane.terminal.term_view() {
            if let Err(message) = self.organism_hub.inspect(&self.window, &view) {
                self.show_toast(message);
            }
        } else {
            self.organism_hub.inspect_vte(&self.window);
        }
    }

    fn emit_block_action(&self, input: VteInput, feature: &str) {
        let pane = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.panes.get(tab.active_pane));
        match pane {
            Some(pane) if pane.mode.uses_term_view() => {
                pane.terminal.emit(input);
            }
            Some(_) => {
                self.show_toast(format!("{feature} is available only in a Block-mode pane."))
            }
            None => self.show_toast("No active terminal pane."),
        }
    }

    /// Parse the find-bar text: `/pattern/` means regex, anything else literal.
    pub(crate) fn search_query(text: &str) -> (String, bool) {
        crate::search::parse_find_query(text)
    }

    fn toggle_palette(&mut self, mode: palette::PaletteMode, sender: &ComponentSender<Self>) {
        self.refresh_workflows_async(sender);
        let history = self
            .config
            .borrow()
            .active_command_history_path()
            .map(std::path::PathBuf::from);
        let live_history = self
            .active_terminal()
            .map(TermCtl::command_history)
            .unwrap_or_default();
        self.command_palette
            .emit(dialogs::command_palette::PaletteMsg::Toggle {
                workflow_target: self.active_pane_id(),
                mode,
                history_path: history,
                live_history,
            });
    }

    pub(crate) fn copy_history_directory(&self, directory: &str, captured: Option<u64>) {
        let allowed = self.tabs.get(self.active).is_some_and(|tab| {
            !tab.private_title
                && tab.panes.get(tab.active_pane).is_some_and(|pane| {
                    captured == Some(pane.id) && pane.terminal.widget().is_mapped()
                })
        }) && self.workspace_stack.visible_child_name().as_deref()
            == Some("terminal")
            && palette::history_age::copyable_directory(directory);
        if allowed {
            self.window.clipboard().set_text(directory);
            self.show_live_toast(&self.workspace_toast, "Recorded directory copied.");
        } else {
            self.show_live_toast(
                &self.workspace_toast,
                "The recorded directory is unavailable or private.",
            );
        }
    }

    pub(crate) fn copy_current_directory(&self, target: Option<u64>) {
        let directory = self.tabs.get(self.active).and_then(|tab| {
            let pane = tab.panes.get(tab.active_pane)?;
            if tab.private_title
                || target != Some(pane.id)
                || self.workspace_stack.visible_child_name().as_deref() != Some("terminal")
                || !pane.terminal.widget().is_mapped()
            {
                return None;
            }
            let remote = pane.cwd_external
                || tab
                    .remote
                    .as_ref()
                    .is_some_and(|remote| remote.pane_id == pane.id);
            let directory = if remote {
                pane.cwd.clone()
            } else {
                pane.working_directory_for_launch()
            }?;
            (directory.len() <= 16 * 1024
                && std::path::Path::new(&directory).is_absolute()
                && jterm_core::execution_journal::is_valid_jsh_cwd(&directory))
            .then_some(directory)
        });
        let Some(directory) = directory else {
            self.show_live_toast(
                &self.workspace_toast,
                "The original pane's directory is unavailable or private.",
            );
            return;
        };
        self.window.clipboard().set_text(&directory);
        self.show_live_toast(&self.workspace_toast, "Current directory copied.");
    }

    pub(crate) fn select_workspace_wallpaper(&mut self, theme: crate::welcome_scene::WelcomeTheme) {
        if self.safe_mode {
            self.show_live_toast(
                &self.workspace_toast,
                "Wallpaper changes are unavailable in safe mode.",
            );
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            config.welcome_theme = theme;
            config.workspace_wallpaper = true;
        }
        self.sync_terminal_configs();
        self.persist_config();
        self.show_live_toast(
            &self.workspace_toast,
            &format!("Wallpaper: {} · {}", theme.label(), theme.chinese_name()),
        );
    }

    fn change_workspace_wallpaper(&mut self, action: Action) {
        if self.safe_mode {
            self.show_live_toast(
                &self.workspace_toast,
                "Wallpaper changes are unavailable in safe mode.",
            );
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            match action {
                Action::ToggleWallpaperAnimation => {
                    config.wallpaper_animation = !config.wallpaper_animation;
                }
                Action::ShowWorkspaceWallpaper => config.workspace_wallpaper = true,
                Action::HideWorkspaceWallpaper => config.workspace_wallpaper = false,
                Action::ToggleWorkspaceWallpaper => {
                    config.workspace_wallpaper = !config.workspace_wallpaper
                }
                Action::NextWallpaper | Action::PreviousWallpaper => {
                    config.welcome_theme =
                        config
                            .welcome_theme
                            .offset(if action == Action::NextWallpaper {
                                1
                            } else {
                                -1
                            });
                    config.workspace_wallpaper = true;
                }
                _ => return,
            }
        }
        self.sync_terminal_configs();
        self.persist_config();
        let config = self.config.borrow();
        self.show_live_toast(
            &self.workspace_toast,
            &if action == Action::ToggleWallpaperAnimation {
                if config.wallpaper_animation {
                    "Wallpaper animation resumed.".into()
                } else {
                    "Wallpaper animation paused.".into()
                }
            } else if config.workspace_wallpaper {
                format!("Wallpaper: {}", config.welcome_theme.label())
            } else {
                "Workspace wallpaper hidden.".into()
            },
        );
    }

    pub(crate) fn execute_action(&mut self, action: Action, sender: &ComponentSender<AppModel>) {
        match action {
            Action::NewShellTab
            | Action::NewBlockTab
            | Action::NewUnifiedTab
            | Action::NewChatTab => {
                if !self.safe_mode {
                    let startup = self.config.borrow().startup_commands.clone();
                    self.add_tab_in_mode(startup, action.new_tab_mode(), sender);
                }
            }
            Action::NewTab => {
                let startup = self.config.borrow().startup_commands.clone();
                self.add_tab(startup, sender);
            }
            Action::CloseTab => {
                if let Some(tab) = self.tabs.get(self.active) {
                    let id = tab.id;
                    self.request_close_tab(id, sender);
                }
            }
            Action::ClosePaneOrTab => {
                if let Some(tab) = self.tabs.get(self.active) {
                    let tab_id = tab.id;
                    if tab.panes.len() > 1 {
                        let pane_id = tab.panes[tab.active_pane].id;
                        self.request_close_pane(pane_id, sender);
                    } else {
                        self.request_close_tab(tab_id, sender);
                    }
                }
            }
            Action::SplitHorizontal => self.split_active(gtk::Orientation::Horizontal, sender),
            Action::SplitVertical => self.split_active(gtk::Orientation::Vertical, sender),
            Action::CyclePaneFocusForward => self.cycle_visible_pane_focus(1),
            Action::CyclePaneFocusBackward => self.cycle_visible_pane_focus(-1),
            Action::FocusPaneLeft => self.focus_pane_directional(Direction::Left),
            Action::FocusPaneRight => self.focus_pane_directional(Direction::Right),
            Action::FocusPaneUp => self.focus_pane_directional(Direction::Up),
            Action::FocusPaneDown => self.focus_pane_directional(Direction::Down),
            Action::ResizePaneLeft => self.resize_pane(gtk::Orientation::Horizontal, -40),
            Action::ResizePaneRight => self.resize_pane(gtk::Orientation::Horizontal, 40),
            Action::ResizePaneUp => self.resize_pane(gtk::Orientation::Vertical, -40),
            Action::ResizePaneDown => self.resize_pane(gtk::Orientation::Vertical, 40),
            Action::TogglePaneZoom => self.toggle_pane_zoom(),
            Action::EqualizePanes => self.equalize_panes(),
            Action::SwapPanes => self.swap_active_pane_with_next(),
            Action::MovePaneToNewTab => self.move_pane_to_new_tab(sender),
            Action::QuickSelect => self.open_quick_select(self.active_pane_id()),
            Action::Copy => {
                if self.ai_panel_contains_focus() {
                    self.ai_panel
                        .emit(dialogs::ai_panel::AiPanelMsg::CopyFocused);
                } else if let Some(t) = self.clipboard_terminal() {
                    t.emit(VteInput::Copy);
                }
            }
            Action::Paste => {
                if self.ai_panel_contains_focus() {
                    self.ai_panel
                        .emit(dialogs::ai_panel::AiPanelMsg::PasteFocused);
                } else if let Some(t) = self.clipboard_terminal() {
                    // Reserve the clipboard read before the next native key.
                    // A second component message can arrive after that key.
                    if let Some(view) = t.term_view() {
                        view.paste_from_clipboard();
                    } else {
                        t.emit(VteInput::Paste);
                    }
                }
            }
            Action::FontIncrease => {
                let s = (self.font_scale + FONT_STEP).min(10.0);
                // Same apply-and-persist path as the settings dialog, so the
                // hotkey survives restarts like it does in ember/frost.
                self.apply_font_scale_step(s, sender);
            }
            Action::FontDecrease => {
                let s = (self.font_scale - FONT_STEP).max(0.1);
                self.apply_font_scale_step(s, sender);
            }
            Action::FontReset => self.apply_font_scale_step(1.0, sender),
            Action::OpacityIncrease => {
                let o = (self.window_opacity + OPACITY_STEP).clamp(0.01, 1.0);
                // Same apply-and-persist path as the settings dialog, so the
                // hotkey survives restarts like it does in ember/frost.
                self.apply_settings_opacity(o);
                self.show_opacity_toast();
            }
            Action::OpacityDecrease => {
                let o = (self.window_opacity - OPACITY_STEP).clamp(0.01, 1.0);
                self.apply_settings_opacity(o);
                self.show_opacity_toast();
            }
            Action::ToggleSidebar => self.toggle_sidebar(),
            Action::CopyCurrentDirectory => self.copy_current_directory(self.active_pane_id()),
            Action::ToggleWorkspaceWallpaper
            | Action::ShowWorkspaceWallpaper
            | Action::HideWorkspaceWallpaper
            | Action::ToggleWallpaperAnimation
            | Action::NextWallpaper
            | Action::PreviousWallpaper => {
                self.change_workspace_wallpaper(action);
            }
            Action::OpenVim9Ide => {
                if self.safe_mode {
                    self.show_toast("Vim9 IDE is unavailable in safe mode.");
                    return;
                }
                if self.tabs.get(self.active).is_some_and(|tab| {
                    tab.panes.get(tab.active_pane).is_some_and(|pane| {
                        pane.cwd_external
                            || tab
                                .remote
                                .as_ref()
                                .is_some_and(|remote| remote.pane_id == pane.id)
                    })
                }) {
                    self.show_toast(
                        "Vim9 IDE opens local projects. Select a local terminal pane first.",
                    );
                    return;
                }
                let root = self
                    .active_cwd()
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| std::path::PathBuf::from("/"));
                if let Err(error) =
                    crate::vim9_ide::launch(jterm_core::vim9::Vim9EntryRequest::user_action(root))
                {
                    self.show_toast(format!("Cannot open Vim9 IDE: {error}"));
                }
            }
            Action::ToggleCommandPalette | Action::OpenPalette => {
                self.toggle_palette(palette::PaletteMode::All, sender);
            }
            Action::OpenHistoryPalette => {
                self.toggle_palette(palette::PaletteMode::History, sender);
            }
            Action::OpenWorkflows => {
                self.toggle_palette(palette::PaletteMode::Workflows, sender);
            }
            Action::AsciiOrganismHello => {
                self.greet_ascii_organism(self.active_pane_id());
            }
            Action::InspectAsciiOrganism => {
                self.inspect_ascii_organism(self.active_pane_id());
            }
            Action::PauseEvaCloud => {
                crate::eva_companion::pause_cloud(self.window.upcast_ref());
            }
            Action::AskEva | Action::ExplainWithEva | Action::ShowEvaNeedsYou => {
                use crate::eva_companion::{open_work_card, WorkCardEntry};
                let entry = match action {
                    Action::ExplainWithEva => WorkCardEntry::ExplainSelection,
                    Action::ShowEvaNeedsYou => WorkCardEntry::NeedsYou,
                    _ => WorkCardEntry::Ask,
                };
                open_work_card(self.window.upcast_ref(), entry);
            }
            // These actions require the palette's captured opening target.
            // A generic action dispatch must never retarget the current pane.
            Action::ExpandVteCompanion | Action::CollapseVteCompanion => {}
            Action::ToggleSettings => {
                let config = self.config.borrow();
                let font_desc = gtk::pango::FontDescription::from_string(&config.font_desc);
                let family = font_desc
                    .family()
                    .map(|family| family.to_string())
                    .unwrap_or_default();
                let (font_names, font) = dialogs::settings::font_choices(
                    self.settings_font_names.as_ref().clone(),
                    &family,
                );
                let theme = self
                    .themes
                    .iter()
                    .position(|candidate| candidate.name == config.theme_name)
                    .unwrap_or(0) as u32;
                self.settings.emit(dialogs::settings::SettingsMsg::Toggle(
                    Box::new(dialogs::settings::SettingsValues {
                        theme,
                        font,
                        font_desc: config.font_desc.clone(),
                        font_size: font_desc.size() as f64 / gtk::pango::SCALE as f64,
                        font_scale: self.font_scale,
                        ui_font_size: font::ui_font_size(&config),
                        ui_font_scale: font_groups::ui_scale(
                            config.default_font_scale,
                            config.ui_font_scale,
                        ),
                        opacity: self.window_opacity,
                        scrollback: config.terminal_scrollback_lines as f64,
                        terminal_mode: config.terminal_mode_for_save().presentation_index(),
                        block_compact: config.block_compact,
                        show_welcome_on_startup: config.show_welcome_on_startup,
                        welcome_theme: config.welcome_theme,
                        workspace_wallpaper: config.workspace_wallpaper,
                        wallpaper_animation: config.wallpaper_animation,
                        command_history: config.command_history_enabled,
                        eva_companion_enabled: self.config.borrow().eva_companion_enabled,
                        ascii_organism_enabled: config.ascii_organism_enabled,
                        ascii_organism_motion: match config.ascii_organism_motion {
                            None => 0,
                            Some(config::OrganismMotion::Full) => 1,
                            Some(config::OrganismMotion::Calm) => 2,
                            Some(config::OrganismMotion::Static) => 3,
                        },
                        ai_enabled: config.ai_enabled,
                        ai_panel_visible: config.ai_panel_visible,
                        ai_panel_width: config.ai_panel_width as f64,
                        agent_enabled: config.agent_enabled,
                        command_correction_enabled: config.command_correction_enabled,
                        ai_provider: match config.ai_provider.as_str() {
                            "openai-compatible" => 1,
                            "ollama" => 2,
                            _ => 0,
                        },
                        ai_model: config.ai_model.clone(),
                        ai_base_url: config.ai_base_url.clone(),
                        ai_api_key_file: config.ai_api_key_file.clone(),
                        ai_max_tokens: config.ai_max_tokens as f64,
                        ai_redact_secrets: config.ai_redact_secrets,
                        ai_stream: config.ai_stream,
                        agent_max_turns: config.agent_max_turns as f64,
                        safe_mode: self.safe_mode,
                        notifications: config.notify_long_blocks,
                        remote_clipboard: config.allow_remote_clipboard_write,
                        remote_hosts: config.remote_hosts.clone(),
                    }),
                    font_names,
                    self.window.clone(),
                ));
            }
            Action::OpenWelcome => {
                if self.safe_mode {
                    self.show_toast("Notebooks are unavailable in safe mode.");
                } else {
                    match workflows::welcome_notebook_path() {
                        Some(path) => self.notebook.emit(notebook::NotebookMsg::Open(path)),
                        None => self.show_toast(
                            "Welcome notebook was not found. Reinstall anvil's shared assets.",
                        ),
                    }
                }
            }
            Action::InstallJsh => self.install_or_update_jsh(sender),
            Action::ToggleSearch => self.toggle_search(),
            Action::ReloadConfig => self.reload_config_explicit(sender),
            Action::MoveTabLeft => self.move_tab(-1, sender),
            Action::MoveTabRight => self.move_tab(1, sender),
            Action::DuplicateTab => self.duplicate_active_tab(sender),
            Action::ToggleTabMarked => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.marked = !tab.marked;
                }
                self.sync_tab_strip();
            }
            Action::ToggleTabPinned => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.pinned = !tab.pinned;
                }
                self.reorder_pinned_first();
                self.rebuild_tab_strip(sender);
            }
            Action::ToggleTabPlacement => self.toggle_tab_placement(),
            Action::CloseSelectedTabs => self.close_marked_tabs(sender),
            Action::FilterTabs => self.open_tab_filter(),
            Action::PrevTab => self.switch_tab(-1, sender),
            Action::NextTab => self.switch_tab(1, sender),
            Action::SwitchToLastUsedTab => self.switch_to_last_used_tab(sender),
            Action::ScrollUp => {
                if let Some(t) = self.active_terminal() {
                    t.emit(VteInput::ScrollLines(-3));
                } else {
                    self.show_toast(scroll_empty_notice());
                }
            }
            Action::ScrollDown => {
                if let Some(t) = self.active_terminal() {
                    t.emit(VteInput::ScrollLines(3));
                } else {
                    self.show_toast(scroll_empty_notice());
                }
            }
            Action::FilterFailedBlocks => {
                self.emit_block_action(VteInput::FilterFailedBlocks, "Failed-block navigation");
            }
            Action::FilterSlowBlocks => {
                self.emit_block_action(VteInput::FilterSlowBlocks, "Slow-block navigation");
            }
            Action::FilterPinnedBlocks => {
                self.emit_block_action(VteInput::FilterPinnedBlocks, "Bookmarked-block navigation");
            }
            Action::JumpToPrevPinned => {
                self.emit_block_action(VteInput::JumpToPrevPinned, "Bookmarked-block navigation");
            }
            Action::JumpToNextPinned => {
                self.emit_block_action(VteInput::JumpToNextPinned, "Bookmarked-block navigation");
            }
            Action::JumpToPrevFailed => {
                self.emit_block_action(VteInput::JumpToPrevFailed, "Failed-block navigation");
            }
            Action::JumpToNextFailed => {
                self.emit_block_action(VteInput::JumpToNextFailed, "Failed-block navigation");
            }
            Action::ExportSessionMarkdown => {
                self.emit_block_action(VteInput::ExportSessionMarkdown, "Session export");
            }
            Action::ExportSessionJson => {
                self.emit_block_action(VteInput::ExportSessionJson, "Session export");
            }
            Action::ClearBlockFilter => {
                self.emit_block_action(VteInput::ClearBlockFilter, "Block navigation");
            }
            Action::SelectAllBlocks => {
                self.emit_block_action(VteInput::SelectAllBlocks, "Block selection");
            }
            Action::ClearBlocks => {
                self.emit_block_action(VteInput::ClearBlocks, "Clearing finished blocks");
            }
            Action::UndoClearBlocks => {
                self.emit_block_action(VteInput::UndoClearBlocks, "Restoring cleared blocks");
            }
            Action::DeleteSelectedBlocks => {
                self.emit_block_action(VteInput::DeleteSelectedBlocks, "Deleting selected blocks");
            }
            Action::CollapseAllBlocks => {
                self.emit_block_action(VteInput::CollapseAllBlocks, "Block folding");
            }
            Action::ExpandAllBlocks => {
                self.emit_block_action(VteInput::ExpandAllBlocks, "Block folding");
            }
            Action::CollapseSelectedBlocks => {
                self.emit_block_action(VteInput::CollapseSelectedBlocks, "Selected output folding");
            }
            Action::ExpandSelectedBlocks => {
                self.emit_block_action(VteInput::ExpandSelectedBlocks, "Selected output folding");
            }
            Action::ToggleBlockCollapsed => {
                self.emit_block_action(VteInput::ToggleBlockCollapsed, "Block folding");
            }
            Action::ReinputSelectedCommands => {
                self.emit_block_action(
                    VteInput::ReinputSelectedCommands,
                    "Selected-command recall",
                );
            }
            Action::QuickSwitchTab(n) => {
                let target = self.tab_navigation.numbered(n);
                if let Some(id) = target {
                    self.select_tab(id, sender);
                } else {
                    self.show_toast(quick_switch_empty_notice());
                }
            }
            Action::ShowRemoteDesktop => {
                if self.safe_mode {
                    self.show_toast("Remote connections are disabled in safe mode.");
                } else {
                    crate::jwm_remote_gtk::present(&self.window, &self.remote_desktop_window);
                }
            }
            Action::ShowRemotePicker => {
                if self.safe_mode {
                    self.show_toast("Remote connections are disabled in safe mode.");
                    return;
                }
                // Gate borrowed runtime objects before cloning or deriving
                // picker text. Keep the original config index so skipping an
                // invalid draft cannot redirect activation to another host.
                let hosts: Vec<_> = self
                    .config
                    .borrow()
                    .remote_hosts
                    .iter()
                    .take(config::MAX_REMOTE_HOSTS)
                    .enumerate()
                    .filter_map(|(index, host)| match config::validate_remote_host(host) {
                        Ok(()) => Some((index, host.clone())),
                        Err(_) => None,
                    })
                    .collect();
                if hosts.is_empty() {
                    self.show_toast(format!(
                        "No remote hosts are configured. Add [[remote_hosts]] in {}.",
                        config_file_path().display()
                    ));
                } else {
                    self.remote_picker
                        .emit(dialogs::remote_picker::RemotePickerMsg::Toggle(hosts));
                }
            }
            Action::ToggleDebugDashboard => {
                let info = self.debug_info_snapshot();
                self.debug_dashboard
                    .emit(dialogs::debug_dashboard::DebugDashboardMsg::Toggle(info));
            }
            Action::ConnectRemote(n) => {
                if self.safe_mode {
                    self.show_toast("Remote connections are disabled in safe mode.");
                    return;
                }
                let host = {
                    let config = self.config.borrow();
                    config::checked_remote_host(&config.remote_hosts, n as usize).cloned()
                };
                match host {
                    Ok(host) => self.add_remote_tab(&host, sender),
                    Err(message) => self.show_toast(message),
                }
            }
            Action::ToggleAiPanel | Action::OpenAiPanel => {
                let visible = self.ai_panel_visible.get()
                    && self.shell.inspector_is_shown()
                    && self.shell.inspector_live_is_selected();
                match action.ai_panel_target_visibility(visible) {
                    Some(true) => self.show_ai_session_panel(),
                    Some(false) => self.set_ai_panel_visible(false, true),
                    None => unreachable!("matched only AI-panel actions"),
                }
            }
            Action::AskAiAboutSelectedBlock => {
                self.emit_block_action(
                    VteInput::AskAiAboutSelectedBlock,
                    "AI context for a finished block",
                );
            }
            Action::OpenCodexCli
            | Action::OpenAgyCli
            | Action::ResumeCodexCli
            | Action::ResumeAgyCli => self.open_cli_tab(action, self.active_pane_id(), sender),
            Action::OpenCodexIde => sender.input(AppMsg::OpenCodexIde),
            Action::OpenAgentSessions => self.open_agent_sessions(),
            Action::OpenCodexSessions => {
                self.session_sidebar.show_codex_sessions();
                self.open_agent_sessions();
            }
            Action::OpenAgent => {
                self.open_agent_panel(sender);
            }
            Action::ToggleTasksPanel => {
                self.toggle_tasks_panel(sender);
            }
            Action::CrossBlockSearch => {
                self.emit_block_action(VteInput::CrossBlockSearch, "Cross-block search");
            }
            Action::PreviousCommand => {
                self.emit_block_action(VteInput::PreviousCommand, "Unified command navigation")
            }
            Action::NextCommand => {
                self.emit_block_action(VteInput::NextCommand, "Unified command navigation")
            }
            Action::ReturnToLive => {
                self.emit_block_action(VteInput::ReturnToLive, "Return to live")
            }
            Action::CopyCurrentCommand => {
                self.emit_block_action(VteInput::CopyCurrentCommand, "Current-command copy")
            }
            Action::CompareCommandOutput => {
                self.emit_block_action(VteInput::CompareCommandOutput, "Command output comparison")
            }
        }
    }
}

pub(crate) fn font_scale_toast_title(scale: f64) -> String {
    format!("Font: {:.0}%", scale * 100.0)
}

/// Ctrl+1…9 / Ctrl+9 with no window tabs used to look like a dead shortcut.
pub(crate) fn quick_switch_empty_notice() -> &'static str {
    "No tabs to switch to."
}

/// Shift+PageUp/PageDown (or the bound scroll actions) with no terminal pane.
pub(crate) fn scroll_empty_notice() -> &'static str {
    "No active terminal pane."
}

#[cfg(test)]
mod tests {
    #[test]
    fn explicit_hello_never_substitutes_a_new_or_missing_target() {
        assert!(super::hello_target_is_current(Some(7), Some(7)));
        for (captured, current) in [
            (None, None),
            (None, Some(7)),
            (Some(7), None),
            (Some(7), Some(8)),
        ] {
            assert!(!super::hello_target_is_current(captured, current));
        }
    }

    #[test]
    fn explicit_hello_keeps_the_palette_target_and_has_no_terminal_write_path() {
        let palette = include_str!("dialogs/command_palette.rs");
        let accept = palette
            .split("fn accept(")
            .nth(1)
            .unwrap()
            .split("fn spawn_history_snapshot_load")
            .next()
            .unwrap();
        assert!(accept.contains("PaletteOutput::AsciiOrganismHello(workflow_target)"));
        assert!(
            accept
                .find("let workflow_target = self.workflow_target")
                .unwrap()
                < accept.find("self.close_opening(widgets)").unwrap()
        );
        let main = include_str!("main.rs");
        assert!(main
            .contains("AppMsg::AsciiOrganismHello(pane_id) => self.greet_ascii_organism(pane_id)"));
        let source = include_str!("action_ops.rs");
        let method = source
            .split("pub(crate) fn greet_ascii_organism(")
            .nth(1)
            .unwrap()
            .split("fn emit_block_action(")
            .next()
            .unwrap();
        for guard in [
            "self.safe_mode",
            "self.find_pane(id)",
            "hello_target_is_current",
            "pane.cwd_external",
            "remote.pane_id == pane.id",
            "pane.terminal.term_view()",
        ] {
            assert!(method.contains(guard));
        }
        assert!(method.contains("self.organism_hub.say_hello(&view)"));
        for forbidden in [
            "write_bytes",
            "write_input",
            "VteInput",
            "grab_focus",
            "unwrap_or_else",
        ] {
            assert!(!method.contains(forbidden));
        }
    }

    use super::{font_scale_toast_title, quick_switch_empty_notice, scroll_empty_notice};

    #[test]
    fn font_scale_toast_reads_as_a_percent() {
        assert_eq!(font_scale_toast_title(1.0), "Font: 100%");
        assert_eq!(font_scale_toast_title(1.25), "Font: 125%");
        assert_eq!(font_scale_toast_title(0.5), "Font: 50%");
    }

    #[test]
    fn quick_switch_with_no_tabs_explains_itself() {
        assert_eq!(quick_switch_empty_notice(), "No tabs to switch to.");
    }

    #[test]
    fn scroll_with_no_terminal_explains_itself() {
        assert_eq!(scroll_empty_notice(), "No active terminal pane.");
    }
}
