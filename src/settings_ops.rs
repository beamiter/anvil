//! Settings mutations and live propagation to existing panes.
//!
//! Settings continue to arrive as `AppMsg` variants through the same Relm4
//! component update loop. These methods only isolate the mutation and broadcast
//! details from `main.rs`.

use super::*;

impl AppModel {
    pub(crate) fn apply_settings_theme(&mut self, idx: usize) {
        if let Some(theme) = self.themes.get(idx).cloned() {
            {
                let mut config = self.config.borrow_mut();
                config.theme_name = theme.name.clone();
                config.foreground = theme.foreground;
                config.background = theme.background;
                config.cursor = theme.cursor;
                config.cursor_foreground = theme.cursor_foreground;
                config.palette = theme.palette;
            }
            self.sync_terminal_configs();
            for tab in &self.tabs {
                for pane in &tab.panes {
                    pane.terminal.emit(VteInput::ApplyTheme);
                }
            }
            self.apply_dynamic_css();
            self.persist_config();
        }
    }

    pub(crate) fn apply_settings_font_desc(&mut self, desc: String) {
        {
            let mut config = self.config.borrow_mut();
            font::freeze_ui_font(&mut config);
            config.font_desc = desc.clone();
        }
        self.sync_terminal_configs();
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.terminal.emit(VteInput::SetFont(desc.clone()));
            }
        }
        self.apply_dynamic_css();
        self.persist_config();
    }

    pub(crate) fn apply_settings_font_scale(&mut self, scale: f64) {
        self.stage_font_scale(scale);
        self.persist_config();
    }

    /// Apply a font scale to the live panes and the in-memory config without
    /// touching disk. Both the settings dialog and the hotkey/Ctrl+wheel path
    /// go through here; only the write policy differs.
    pub(crate) fn stage_font_scale(&mut self, scale: f64) {
        {
            let mut config = self.config.borrow_mut();
            font::freeze_ui_font(&mut config);
            config.default_font_scale = scale;
        }
        self.sync_terminal_configs();
        self.set_font_scale_all(scale);
        self.apply_dynamic_css();
    }

    /// Hotkey / Ctrl+wheel path: apply immediately, write the config once the
    /// steps stop arriving. A wheel notch train would otherwise rewrite the
    /// config file on every notch.
    pub(crate) fn apply_font_scale_step(&mut self, scale: f64, sender: &ComponentSender<AppModel>) {
        self.stage_font_scale(scale);
        self.show_font_toast();
        self.schedule_font_persist(sender);
    }

    fn schedule_font_persist(&self, sender: &ComponentSender<AppModel>) {
        let generation = self.font_persist_generation.get().wrapping_add(1);
        self.font_persist_generation.set(generation);
        let token = Rc::clone(&self.font_persist_generation);
        let sender = sender.clone();
        glib::timeout_add_local_once(FONT_PERSIST_DEBOUNCE, move || {
            // A newer step superseded this one; it owns the write instead.
            if token.get() == generation {
                sender.input(AppMsg::PersistFontScale);
            }
        });
    }

    pub(crate) fn apply_group_font_step(
        &mut self,
        group: font_groups::FontGroup,
        delta: f64,
        sender: &ComponentSender<AppModel>,
    ) {
        let scale = {
            let mut config = self.config.borrow_mut();
            font::freeze_ui_font(&mut config);
            let mut content = config.default_font_scale;
            let mut ui = config.ui_font_scale;
            let current = match group {
                font_groups::FontGroup::Ui => font_groups::ui_scale(content, ui),
                font_groups::FontGroup::Content => content,
            };
            font_groups::set_scale(&mut content, &mut ui, group, current + delta);
            config.default_font_scale = content;
            config.ui_font_scale = ui;
            match group {
                font_groups::FontGroup::Ui => ui.unwrap_or(content),
                font_groups::FontGroup::Content => content,
            }
        };
        if group == font_groups::FontGroup::Content {
            self.sync_terminal_configs();
            self.set_font_scale_all(scale);
        }
        self.apply_dynamic_css();
        self.schedule_font_persist(sender);
    }

    pub(crate) fn apply_settings_ui_font_size(&mut self, size: f64) {
        if !size.is_finite() {
            return;
        }
        let mut config = self.config.borrow_mut();
        font::freeze_ui_font(&mut config);
        config.ui_font_size = Some(size.clamp(6.0, 72.0));
        drop(config);
        self.apply_dynamic_css();
        self.persist_config();
    }

    pub(crate) fn apply_settings_ui_font_scale(&mut self, scale: f64) {
        if !scale.is_finite() {
            return;
        }
        {
            let mut config = self.config.borrow_mut();
            font::freeze_ui_font(&mut config);
            config.ui_font_scale = Some(scale.clamp(0.1, 10.0));
        }
        self.apply_dynamic_css();
        self.persist_config();
    }

    pub(crate) fn apply_settings_opacity(&mut self, opacity: f64) {
        self.set_window_opacity(opacity);
        self.config.borrow_mut().window_opacity = opacity;
        self.persist_config();
    }

    pub(crate) fn apply_settings_scrollback(&mut self, lines: u32) {
        self.config.borrow_mut().terminal_scrollback_lines = lines;
        self.sync_terminal_configs();
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.terminal.emit(VteInput::SetScrollback(lines as i64));
            }
        }
        self.persist_config();
    }

    pub(crate) fn apply_settings_terminal_mode(&mut self, mode: usize) {
        if self.safe_mode {
            self.show_toast("Terminal mode is fixed to VTE in safe mode.");
            return;
        }
        let Some(&mode) = TerminalMode::PRESENTATIONS.get(mode) else {
            return;
        };
        self.config.borrow_mut().set_terminal_mode(mode);
        self.persist_config();
        self.show_toast("Saved the default mode for new local tabs.");
    }

    pub(crate) fn apply_settings_block_compact(&mut self, enabled: bool) {
        self.config.borrow_mut().block_compact = enabled;
        // `reload_config` edge-detects this value and applies density to every
        // existing Block pane. Keep that config-sync message as the single
        // mutation/geometry-sync path rather than following it with a second
        // density command for the same change.
        self.sync_terminal_configs();
        self.persist_config();
        self.show_toast("Block density updated.");
    }

    pub(crate) fn apply_settings_show_welcome_on_startup(&mut self, enabled: bool) {
        if self.safe_mode {
            return;
        }
        self.config.borrow_mut().show_welcome_on_startup = enabled;
        self.persist_config();
        self.show_toast(if enabled {
            "Welcome page enabled for app startup."
        } else {
            "Welcome page disabled for future app launches."
        });
    }

    pub(crate) fn apply_settings_command_history(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("Command history is disabled in safe mode.");
            return;
        }
        let mut config = self.config.borrow_mut();
        let changed = config.command_history_enabled != enabled;
        config.command_history_enabled = enabled;
        let unavailable = enabled && config.active_command_history_path().is_none();
        drop(config);
        if changed {
            self.sync_command_history_access(true);
        }
        self.sync_terminal_configs();
        self.persist_config();
        self.show_toast(if unavailable {
            "Command history needs a valid path. Check the configuration with --doctor."
        } else {
            "Command history preference updated."
        });
    }

    /// Every accepted ASCII setting transition confirms the authoritative pair
    /// through the same Settings input queue, including external reloads.
    pub(crate) fn sync_ascii_organism_settings_dialog(&self) {
        let (enabled, motion) = {
            let config = self.config.borrow();
            let motion = match config.ascii_organism_motion {
                None => 0,
                Some(config::OrganismMotion::Full) => 1,
                Some(config::OrganismMotion::Calm) => 2,
                Some(config::OrganismMotion::Static) => 3,
            };
            (config.ascii_organism_enabled, motion)
        };
        self.settings
            .emit(dialogs::settings::SettingsMsg::SyncAsciiOrganism { enabled, motion });
    }

    pub(crate) fn apply_settings_ascii_organism(&mut self, enabled: bool) {
        if self.safe_mode {
            self.sync_ascii_organism_settings_dialog();
            self.show_toast("ASCII organism is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ascii_organism_enabled = enabled;
        self.sync_ascii_organism_settings_dialog();
        self.organism_hub.sync_ascii_organism_settings();
        self.sync_terminal_configs();
        self.sync_organism_focus();
        self.persist_config();
        self.show_toast(if enabled {
            "ASCII organism enabled. Traditional VTE has limited display support."
        } else {
            "ASCII organism hidden in all open panes."
        });
    }

    pub(crate) fn apply_settings_ascii_organism_motion(&mut self, motion: u32) {
        if self.safe_mode {
            self.sync_ascii_organism_settings_dialog();
            self.show_toast("ASCII organism is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ascii_organism_motion = match motion {
            1 => Some(config::OrganismMotion::Full),
            2 => Some(config::OrganismMotion::Calm),
            3 => Some(config::OrganismMotion::Static),
            _ => None,
        };
        self.sync_ascii_organism_settings_dialog();
        self.organism_hub.sync_ascii_organism_settings();
        self.sync_terminal_configs();
        self.sync_organism_focus();
        self.persist_config();
    }

    pub(crate) fn apply_settings_ai_enabled(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ai_enabled = enabled;
        self.sync_command_history_access(false);
        self.sync_terminal_configs();
        if !enabled {
            self.set_ai_panel_visible(false, false);
            self.agent_close();
            self.close_command_suggestion();
            self.close_all_command_corrections();
        } else {
            self.sync_agent_toggle();
        }
        self.persist_config();
    }

    pub(crate) fn apply_settings_ai_panel_visible(&mut self, visible: bool) {
        if self.safe_mode || !self.config.borrow().ai_enabled {
            return;
        }
        if visible {
            self.show_ai_session_panel();
        } else {
            self.set_ai_panel_visible(false, true);
        }
    }

    pub(crate) fn apply_settings_ai_panel_width(&mut self, width: u32) {
        if self.safe_mode {
            return;
        }
        let width = width.clamp(MIN_AI_PANEL_WIDTH, MAX_AI_PANEL_WIDTH);
        self.config.borrow_mut().ai_panel_width = width;
        self.shell
            .set_sidebar_widths(self.config.borrow().sidebar_width, width);
        self.persist_config();
    }

    pub(crate) fn apply_settings_agent_enabled(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("Shell Agent is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().agent_enabled = enabled;
        self.sync_terminal_configs();
        if !enabled {
            self.agent_close();
        } else {
            self.sync_agent_toggle();
        }
        self.persist_config();
    }

    pub(crate) fn apply_settings_command_correction(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("AI command correction is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().command_correction_enabled = enabled;
        if !enabled {
            self.close_all_command_corrections();
        }
        self.persist_config();
        self.show_toast(if enabled {
            "Review-first command correction enabled."
        } else {
            "Command correction disabled."
        });
    }

    pub(crate) fn apply_settings_ai_provider(&mut self, provider: usize) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ai_provider = match provider {
            1 => "openai-compatible",
            2 => "ollama",
            _ => "anthropic",
        }
        .to_string();
        self.persist_config();
    }

    pub(crate) fn apply_settings_ai_model(&mut self, model: String) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        let model = model.trim();
        if model.is_empty() {
            return;
        }
        self.config.borrow_mut().ai_model = model.to_string();
        self.persist_config();
    }

    /// The settings dialog already wrote the key file (0600, atomic); the app
    /// only records where it lives so future sessions read the same file.
    pub(crate) fn apply_settings_ai_key_file(&mut self, path: String) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        if path.trim().is_empty() {
            return;
        }
        self.config.borrow_mut().ai_api_key_file = Some(path);
        self.persist_config();
        self.show_toast("API key stored.");
    }

    pub(crate) fn apply_settings_ai_base_url(&mut self, base_url: String) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        let base_url = base_url.trim().trim_end_matches('/');
        let provider = self.config.borrow().ai_provider.clone();
        if !config::ai_base_url_is_safe(&provider, base_url) {
            self.show_toast(
                "AI endpoint must use HTTPS; HTTP is allowed only for loopback Ollama.",
            );
            return;
        }
        self.config.borrow_mut().ai_base_url = base_url.to_string();
        self.persist_config();
    }

    pub(crate) fn apply_settings_ai_max_tokens(&mut self, max_tokens: u32) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ai_max_tokens = max_tokens.clamp(64, 32_768);
        self.persist_config();
    }

    pub(crate) fn apply_settings_ai_redact_secrets(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ai_redact_secrets = enabled;
        self.ai_panel
            .emit(dialogs::ai_panel::AiPanelMsg::SetRedactSecrets(enabled));
        self.persist_config();
    }

    /// Applies to the next request; an in-flight panel reply keeps the
    /// transport it started with.
    pub(crate) fn apply_settings_ai_stream(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("AI is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().ai_stream = enabled;
        self.ai_panel
            .emit(dialogs::ai_panel::AiPanelMsg::SetStream(enabled));
        self.persist_config();
    }

    pub(crate) fn apply_settings_agent_max_turns(&mut self, turns: u32) {
        if self.safe_mode {
            self.show_toast("Shell Agent is disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().agent_max_turns = turns.clamp(1, 100);
        self.persist_config();
    }

    pub(crate) fn apply_settings_notifications(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("Notifications are disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().notify_long_blocks = enabled;
        self.sync_terminal_configs();
        self.persist_config();
        self.show_toast("Notification preference updated.");
    }

    /// Recheck the dialog's replacement and the list it edited before adopting
    /// it. A config reload may have advanced the disk revision in the meantime.
    pub(crate) fn apply_settings_remote_hosts(
        &mut self,
        expected: Vec<config::RemoteHost>,
        hosts: Vec<config::RemoteHost>,
        sender: &ComponentSender<AppModel>,
    ) {
        if self.safe_mode {
            self.show_toast("Remote host changes are not saved in safe mode.");
            return;
        }
        let old_hosts = self.config.borrow().remote_hosts.clone();
        if let Err(error) = validate_remote_hosts_update(&old_hosts, &expected, &hosts) {
            self.show_toast(error);
            return;
        }
        self.config.borrow_mut().remote_hosts = hosts;
        self.reconcile_file_tree_remote_hosts(&old_hosts, sender);
        self.persist_config();
    }

    pub(crate) fn apply_settings_remote_clipboard(&mut self, enabled: bool) {
        if self.safe_mode {
            self.show_toast("Remote clipboard writes are disabled in safe mode.");
            return;
        }
        self.config.borrow_mut().allow_remote_clipboard_write = enabled;
        self.sync_terminal_configs();
        self.persist_config();
        self.show_toast("Clipboard policy updated.");
    }
}

fn validate_remote_hosts_update(
    current: &[config::RemoteHost],
    expected: &[config::RemoteHost],
    replacement: &[config::RemoteHost],
) -> Result<(), &'static str> {
    if replacement.len() > config::MAX_REMOTE_HOSTS {
        return Err("Remote hosts were not saved: the host limit is exceeded.");
    }
    let mut names = std::collections::HashSet::new();
    for host in replacement {
        config::validate_remote_host(host)?;
        if !names.insert(&host.name) {
            return Err("Remote hosts were not saved: another host uses the same name.");
        }
    }
    if current != expected {
        return Err(
            "Remote hosts changed while Settings was open. Close and reopen Settings, then reapply your change; no hosts were saved.",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> config::RemoteHost {
        config::RemoteHost {
            name: name.into(),
            host: format!("{name}.example"),
            user: None,
            docker: false,
            deploy_artifact: None,
            remote_shell: "jsh".into(),
            session: None,
            ssh_args: Vec::new(),
            login_shell: true,
            multiplex: true,
            deploy: jterm_core::jsh_remote::Deploy::Off,
        }
    }

    #[test]
    fn stale_dialog_cannot_replace_added_removed_or_changed_remote_profiles() {
        let expected = vec![host("original")];
        let replacement = vec![host("renamed")];
        let mut changed = expected.clone();
        changed[0].ssh_args = vec!["-p".into(), "2222".into()];
        for current in [vec![host("original"), host("new")], Vec::new(), changed] {
            assert!(validate_remote_hosts_update(&current, &expected, &replacement).is_err());
        }
    }

    #[test]
    fn current_dialog_can_add_edit_remove_and_follow_its_previous_edit() {
        let first = vec![host("original")];
        let second = vec![host("original"), host("new")];
        let third = vec![host("renamed"), host("new")];
        for (current, replacement) in [(&first, &second), (&second, &third), (&third, &Vec::new())]
        {
            assert!(validate_remote_hosts_update(current, current, replacement).is_ok());
        }
    }

    #[test]
    fn invalid_dialog_replacements_are_rejected_before_installation() {
        let original = vec![host("original")];
        let mut invalid = host("invalid");
        invalid.host = "-unsafe".into();
        for replacement in [
            vec![invalid],
            vec![host("duplicate"), host("duplicate")],
            vec![host("many"); config::MAX_REMOTE_HOSTS + 1],
        ] {
            assert!(validate_remote_hosts_update(&original, &original, &replacement).is_err());
        }
    }
}
