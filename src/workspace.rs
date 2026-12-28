//! Pane and tab controller state owned by the Relm4 application model.
//!
//! These types still hold GTK widgets and Relm4 controllers; the extraction is
//! an ownership boundary, not a second UI framework or an alternate state loop.

use relm4::gtk;
use relm4::gtk::prelude::*;
use relm4::prelude::Controller;
use relm4::ComponentController;
#[cfg(anvil_legacy_renderer)]
use vte4::TerminalExt;

use crate::config::{self, TerminalMode};
use crate::process;
#[cfg(anvil_legacy_renderer)]
use crate::terminal::VteTerminal;
use crate::terminal::{self, BlockTerminal, VteInput};

/// Backend-neutral controller used by pane-management code.
pub(crate) enum TermCtl {
    #[cfg(anvil_legacy_renderer)]
    Vte(Controller<VteTerminal>),
    Block(Controller<BlockTerminal>),
    #[cfg(anvil_shared_terminal)]
    Shared(crate::shared_terminal::SharedTerminal),
}

impl TermCtl {
    pub(crate) fn mode(&self) -> TerminalMode {
        match self {
            Self::Block(controller) => controller.model().mode(),
            _ => TerminalMode::Vte,
        }
    }

    pub(crate) fn emit(&self, msg: VteInput) {
        match self {
            #[cfg(anvil_legacy_renderer)]
            Self::Vte(controller) => controller.emit(msg),
            Self::Block(controller) => controller.emit(msg),
            #[cfg(anvil_shared_terminal)]
            Self::Shared(view) => view.emit(msg),
        }
    }

    #[cfg(anvil_legacy_renderer)]
    pub(crate) fn vte_companion(
        &self,
    ) -> Option<std::rc::Rc<crate::organism_ui::vte_surface::VteCompanion>> {
        match self {
            #[cfg(anvil_legacy_renderer)]
            Self::Vte(controller) => Some(controller.model().companion()),
            _ => None,
        }
    }

    pub(crate) fn widget(&self) -> gtk::Widget {
        match self {
            #[cfg(anvil_legacy_renderer)]
            Self::Vte(controller) => controller.widget().clone().upcast(),
            Self::Block(controller) => controller.widget().clone().upcast(),
            #[cfg(anvil_shared_terminal)]
            Self::Shared(view) => view.widget.clone(),
        }
    }

    /// Block construction is synchronous in its Relm4 `init`; VTE child spawn
    /// completion arrives later as an output message and therefore has no
    /// synchronous error to expose here.
    pub(crate) fn synchronous_launch_error(&self) -> Option<String> {
        match self {
            Self::Block(controller) => controller.model().launch_error().map(str::to_owned),
            #[cfg(anvil_shared_terminal)]
            Self::Shared(view) => view.launch_error().map(str::to_owned),
            #[cfg(anvil_legacy_renderer)]
            _ => None,
        }
    }

    pub(crate) fn term_view(&self) -> Option<std::rc::Rc<crate::block_view::TermView>> {
        match self {
            Self::Block(controller) => controller.model().term_view(),
            _ => None,
        }
    }

    /// Most-recent-first command snapshot from the active Block backend.
    /// Plain VTE panes have no structured finished-block history.
    pub(crate) fn command_history(&self) -> Vec<String> {
        match self {
            Self::Block(controller) => controller
                .model()
                .term_view()
                .map(|view| view.command_history())
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Agent execution is intentionally Block-only and requires a clean,
    /// shell-integrated prompt with no existing user or programmatic input.
    pub(crate) fn can_accept_agent_command(&self) -> bool {
        match self {
            Self::Block(controller) => controller.model().can_accept_agent_command(),
            _ => false,
        }
    }

    pub(crate) fn command_prompt_status(&self) -> crate::block_view::CommandPromptStatus {
        match self {
            Self::Block(controller) => controller.model().command_prompt_status(),
            _ => crate::block_view::CommandPromptStatus::ShellIntegrationUnavailable,
        }
    }

    pub(crate) fn agent_command_prompt_status(&self) -> crate::block_view::CommandPromptStatus {
        match self {
            Self::Block(controller) => controller.model().agent_command_prompt_status(),
            _ => crate::block_view::CommandPromptStatus::ShellIntegrationUnavailable,
        }
    }

    pub(crate) fn selected_block_context(
        &self,
        max_output_lines: usize,
    ) -> Option<crate::ai::BlockContext> {
        match self {
            Self::Block(controller) => controller.model().selected_block_context(max_output_lines),
            _ => None,
        }
    }

    /// Agent-task evidence for the selected block; plain VTE panes have no
    /// block provenance and therefore cannot anchor a task.
    pub(crate) fn selected_block_agent_evidence(
        &self,
        max_output_lines: usize,
    ) -> Option<crate::block_view::BlockAgentEvidence> {
        match self {
            Self::Block(controller) => controller
                .model()
                .selected_block_agent_evidence(max_output_lines),
            _ => None,
        }
    }

    pub(crate) fn insert_inline_notice(&self, widget: &gtk::Widget) -> bool {
        match self {
            Self::Block(controller) => controller.model().insert_inline_notice(widget),
            _ => false,
        }
    }

    pub(crate) fn supports_inline_notices(&self) -> bool {
        match self {
            Self::Block(controller) => controller.model().supports_inline_notices(),
            _ => false,
        }
    }

    pub(crate) fn remove_inline_notice(&self, widget: &gtk::Widget) {
        if let Self::Block(controller) = self {
            controller.model().remove_inline_notice(widget);
        }
    }

    pub(crate) fn try_insert_agent_command(&self, command: &str) -> bool {
        match self {
            Self::Block(controller) => controller.model().try_insert_agent_command(command),
            _ => false,
        }
    }

    pub(crate) fn try_run_review_command(&self, command: &str) -> bool {
        match self {
            Self::Block(controller) => controller.model().try_run_review_command(command),
            _ => false,
        }
    }

    pub(crate) fn block_debug_info(&self) -> Option<crate::block_view::DebugInfo> {
        match self {
            Self::Block(controller) => Some(controller.model().debug_info()),
            _ => None,
        }
    }

    #[cfg(anvil_shared_terminal)]
    pub(crate) fn is_standalone_shared(&self) -> bool {
        matches!(self, Self::Shared(view) if view.standalone())
    }

    pub(crate) fn has_pending_launch(&self) -> bool {
        #[cfg(anvil_legacy_renderer)]
        {
            matches!(self, Self::Vte(_))
        }
        #[cfg(not(anvil_legacy_renderer))]
        {
            false
        }
    }

    /// Grid size (cols, rows) of this pane's live terminal. `(0, 0)` means unknown
    /// (e.g. a Block pane whose PTY failed to start), which the bottom bar
    /// renders as no segment at all.
    pub(crate) fn grid_size(&self) -> (u16, u16) {
        let clamp = |count: i64| count.clamp(0, u16::MAX as i64) as u16;
        match self {
            #[cfg(anvil_legacy_renderer)]
            Self::Vte(controller) => {
                let model = controller.model();
                let terminal = model.terminal();
                (clamp(terminal.column_count()), clamp(terminal.row_count()))
            }
            Self::Block(controller) => controller
                .model()
                .grid_size()
                .map(|(cols, rows)| (clamp(cols), clamp(rows)))
                .unwrap_or((0, 0)),
            #[cfg(anvil_shared_terminal)]
            Self::Shared(view) => view.grid_size(),
        }
    }
}

pub(crate) struct Pane {
    pub(crate) terminal: TermCtl,
    /// Status header plus the terminal. This — not `terminal.widget()` — is
    /// what the `gtk::Paned` split tree holds for this pane.
    pub(crate) frame: crate::pane_header::PaneFrame,
    pub(crate) id: u64,
    /// Latest OSC title this pane reported. Tabs already fold this into their
    /// own label, but a split tab needs it per pane.
    pub(crate) title: Option<String>,
    pub(crate) cwd: Option<String>,
    /// The reported cwd belongs to an ssh/mosh/container namespace. It remains
    /// useful as terminal/AI context but must not drive local filesystem work.
    pub(crate) cwd_external: bool,
    pub(crate) session_id: Option<String>,
    pub(crate) history_id: uuid::Uuid,
    pub(crate) mode: TerminalMode,
    pub(crate) probe: terminal::PaneProbe,
    /// Exit code of the last finished block in this pane. Block mode only:
    /// plain VTE panes have no block boundary, so both stay `None` and the
    /// bottom bar simply omits the last-command segment.
    pub(crate) last_exit: Option<i32>,
    /// Wall-clock duration of that block, when one was recorded.
    pub(crate) last_duration_ms: Option<u64>,
    /// Set when this pane hosts a native agent task terminal (the codex CLI or
    /// a validation rerun). Task terminals exist only at runtime: their task
    /// metadata is never persisted, so session snapshots exclude the whole
    /// tab instead of restoring a stray shell inside the task worktree.
    pub(crate) task_role: Option<crate::agent_task::TaskTerminalRole>,
    /// Stable synthetic session identity binding this pane to its task in the
    /// task manager (`anvil-<pid>-<pane_id>`). `None` for ordinary panes.
    pub(crate) task_session_id: Option<String>,
    /// When this pane's bell last became a desktop toast. The limit
    /// (`notify::bell_should_notify`) is per pane, so one agent ringing on
    /// every turn cannot silence another pane's first ring.
    pub(crate) last_bell_toast: Option<std::time::Instant>,
}

impl Pane {
    /// The widget this pane occupies in the split tree.
    pub(crate) fn widget(&self) -> gtk::Widget {
        self.frame.widget()
    }

    pub(crate) fn local_cwd(&self) -> Option<&str> {
        (!self.cwd_external)
            .then_some(self.cwd.as_deref())
            .flatten()
    }

    pub(crate) fn working_directory_for_launch(&self) -> Option<String> {
        if self.cwd_external {
            return None;
        }
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let TermCtl::Shared(view) = &self.terminal {
            if let Some(cwd) = view
                .pane()
                .and_then(|pane| pane.runtime())
                .and_then(|runtime| runtime.inspect_child(jterm_core::process::process_cwd))
            {
                return Some(cwd);
            }
        }
        self.cwd.clone()
    }

    /// A restorable command running in this pane, or `None` when the
    /// foreground process is the pane's normal shell.
    pub(crate) fn restorable_command(&self) -> Option<Vec<String>> {
        process::restorable_command(self.probe.pty_fd.get(), self.probe.shell_pid.get())
    }

    /// A security-gated SSH login observed from the real foreground process.
    /// Unlike generic command restoration this understands jsh's verified
    /// launcher chain and may return its reusable ControlPath separately from
    /// the stable destination argv.
    pub(crate) fn observed_ssh_command(&self) -> Option<process::ObservedSshCommand> {
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let TermCtl::Shared(view) = &self.terminal {
            return view
                .pane()?
                .runtime()?
                .inspect_child(jterm_core::process::observed_ssh_command_via_stat);
        }
        process::observed_ssh_command(self.probe.pty_fd.get(), self.probe.shell_pid.get())
    }

    pub(crate) fn child_cleanup(&self) -> Option<crate::gtk_process::ChildDrain> {
        match &self.terminal {
            TermCtl::Block(controller) => controller
                .model()
                .term_view()
                .map(|view| view.child_lifecycle().into()),
            #[cfg(anvil_legacy_renderer)]
            TermCtl::Vte(controller) => {
                crate::gtk_process::vte_cleanup(controller.model().terminal())
            }
            #[cfg(anvil_shared_terminal)]
            TermCtl::Shared(view) => view.child_cleanup(),
        }
    }

    pub(crate) fn close_blocker(&self) -> Option<String> {
        let foreground = self.foreground_process();
        match &self.terminal {
            TermCtl::Block(controller) => foreground.or_else(|| {
                controller.model().term_view().map_or_else(
                    || Some("Shell activity could not be verified".into()),
                    |view| view.close_blocker(),
                )
            }),
            #[cfg(anvil_legacy_renderer)]
            TermCtl::Vte(controller) => {
                crate::gtk_process::vte_blocker(controller.model().terminal(), foreground)
            }
            #[cfg(anvil_shared_terminal)]
            TermCtl::Shared(view) => view.close_blocker(),
        }
    }

    pub(crate) fn withdrawal_work_probe(&self) -> Box<dyn Fn() -> bool> {
        match &self.terminal {
            TermCtl::Block(controller) => controller.model().term_view().map_or_else(
                || Box::new(|| true) as Box<dyn Fn() -> bool>,
                |view| view.withdrawal_work_probe(),
            ),
            #[cfg(anvil_legacy_renderer)]
            TermCtl::Vte(controller) => {
                crate::gtk_process::vte_withdrawal_work_probe(controller.model().terminal())
            }
            #[cfg(anvil_shared_terminal)]
            TermCtl::Shared(view) => view.withdrawal_work_probe(),
        }
    }

    pub(crate) fn foreground_process(&self) -> Option<String> {
        process::foreground_process_name(self.probe.pty_fd.get(), self.probe.shell_pid.get())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnStatus {
    Connecting,
    Connected,
    Disconnected,
}

#[derive(Clone)]
pub(crate) struct RemoteConn {
    /// Runtime target of the original launch, with an optional learned session.
    pub(crate) host: config::RemoteHost,
    /// Immutable full profile that authorized this connection. Runtime session
    /// learning must never erase the identity used for config remap/revocation.
    /// A temporary interactive launch has no configured profile.
    configured_profile: Option<config::RemoteHost>,
    /// Stable identity of the pane that owns this connection. A tab can also
    /// contain local split panes, so tab-level metadata alone is ambiguous.
    pub(crate) pane_id: u64,
    pub(crate) status: ConnStatus,
    pub(crate) attempt: u32,
    pub(crate) spawn_at: std::time::Instant,
}

impl RemoteConn {
    pub(crate) fn new(configured_profile: config::RemoteHost, pane_id: u64) -> Self {
        Self::with_session_override(configured_profile, pane_id, None)
    }

    pub(crate) fn temporary(host: config::RemoteHost, pane_id: u64) -> Self {
        Self::from_target(host, None, pane_id)
    }

    /// Restore a managed profile while allowing the separately validated pane
    /// snapshot to override only its runtime jsh session id.
    pub(crate) fn with_session_override(
        configured_profile: config::RemoteHost,
        pane_id: u64,
        session_override: Option<String>,
    ) -> Self {
        let mut host = configured_profile.clone();
        if let Some(session) = session_override.filter(|value| config::valid_session_id(value)) {
            host.session = Some(session);
        }
        Self::from_target(host, Some(configured_profile), pane_id)
    }

    fn from_target(
        host: config::RemoteHost,
        configured_profile: Option<config::RemoteHost>,
        pane_id: u64,
    ) -> Self {
        Self {
            host,
            configured_profile,
            pane_id,
            status: ConnStatus::Connecting,
            attempt: 0,
            spawn_at: std::time::Instant::now(),
        }
    }

    pub(crate) fn configured_profile(&self) -> Option<&config::RemoteHost> {
        self.configured_profile.as_ref()
    }

    pub(crate) fn is_temporary(&self) -> bool {
        self.configured_profile.is_none()
    }

    pub(crate) fn checked_launch_argv(&self) -> Result<Vec<String>, &'static str> {
        if self.is_temporary() {
            config::checked_interactive_ssh_argv(&self.host)
        } else {
            config::checked_remote_argv(&self.host)
        }
    }

    /// Learn the authenticated runtime session without changing configured
    /// profile identity. Returns false for a non-jsh identifier.
    pub(crate) fn learn_session(&mut self, session: String) -> bool {
        if !config::valid_session_id(&session) {
            return false;
        }
        self.host.session = Some(session);
        true
    }
}

/// Saved tree position of the active pane while a tab is pane-zoomed.
pub(crate) struct ZoomState {
    pub(crate) tree_root: gtk::Widget,
    pub(crate) pane_widget: gtk::Widget,
    pub(crate) parent: gtk::Paned,
    pub(crate) was_start: bool,
}

pub(crate) struct Tab {
    pub(crate) holder: gtk::Box,
    pub(crate) panes: Vec<Pane>,
    pub(crate) active_pane: usize,
    pub(crate) title: String,
    pub(crate) custom_title: bool,
    pub(crate) bell: bool,
    pub(crate) activity: bool,
    pub(crate) marked: bool,
    pub(crate) pinned: bool,
    pub(crate) private_title: bool,
    pub(crate) id: u64,
    pub(crate) zoom: Option<ZoomState>,
    pub(crate) remote: Option<RemoteConn>,
}

impl Tab {
    pub(crate) fn filter_state(&self, active: bool) -> crate::tab_navigation::TabState {
        crate::tab_navigation::TabState {
            pinned: self.pinned,
            marked: self.marked,
            private: self.private_title,
            active,
            panes: self.panes.len(),
        }
    }
    pub(crate) fn display_title(&self) -> &str {
        if self.private_title {
            "Private"
        } else {
            &self.title
        }
    }
}

#[cfg(test)]
mod remote_conn_tests {
    use super::*;

    fn configured_profile() -> config::RemoteHost {
        config::RemoteHost {
            name: "staging".to_string(),
            host: "staging.example.com".to_string(),
            user: Some("deploy".to_string()),
            docker: false,
            deploy_artifact: None,
            remote_shell: "jsh".to_string(),
            session: Some("configured-session".to_string()),
            ssh_args: vec!["-p".to_string(), "2222".to_string()],
            login_shell: true,
            multiplex: true,
            deploy: jterm_core::jsh_remote::Deploy::Off,
        }
    }

    #[test]
    fn learned_session_changes_only_the_runtime_remote_host() {
        let profile = configured_profile();
        let mut connection = RemoteConn::new(profile.clone(), 7);

        assert_eq!(connection.configured_profile(), Some(&profile));
        assert_eq!(connection.host, profile);
        assert!(connection.learn_session("learned-session".to_string()));
        assert_eq!(connection.host.session.as_deref(), Some("learned-session"));
        assert_eq!(
            connection.configured_profile().unwrap().session.as_deref(),
            Some("configured-session"),
            "runtime OSC state must not rewrite config identity"
        );
    }

    #[test]
    fn restored_session_is_the_only_exception_to_the_frozen_profile() {
        let profile = configured_profile();
        let connection = RemoteConn::with_session_override(
            profile.clone(),
            8,
            Some("restored-session".to_string()),
        );

        assert_eq!(connection.configured_profile(), Some(&profile));
        assert_eq!(connection.host.name, profile.name);
        assert_eq!(connection.host.host, profile.host);
        assert_eq!(connection.host.user, profile.user);
        assert_eq!(connection.host.session.as_deref(), Some("restored-session"));

        let invalid = RemoteConn::with_session_override(
            profile.clone(),
            9,
            Some("invalid session".to_string()),
        );
        assert_eq!(invalid.host, profile, "invalid overrides fail closed");
    }

    #[test]
    fn temporary_reconnect_reuses_the_plain_interactive_launch() {
        let target = configured_profile();
        let expected = config::checked_interactive_ssh_argv(&target).unwrap();
        let mut connection = RemoteConn::temporary(target, 7);

        assert!(connection.configured_profile().is_none());
        assert_eq!(connection.checked_launch_argv().unwrap(), expected);
        assert!(connection.learn_session("remote-shell-session".to_owned()));
        assert_eq!(connection.checked_launch_argv().unwrap(), expected);
        assert_eq!(
            expected.last().map(String::as_str),
            Some("deploy@staging.example.com")
        );
    }
}
