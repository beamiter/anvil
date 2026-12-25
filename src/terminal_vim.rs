//! Local shell capabilities. No terminal output can request a GUI editor here.
pub(crate) const CAPABILITY: &str = "JTERM_JVIDE_TUI";

pub(crate) fn shell_environment(
    argv: &[String],
    auto_gui: bool,
    local: bool,
    prepare_gui: impl FnOnce() -> Vec<(String, String)>,
) -> Vec<(String, String)> {
    let interactive = local && jterm_core::vim9::shell_argv_eligible(argv);
    let mut env = if !auto_gui {
        // Disable an outer terminal's inherited shim or exported Bash function.
        vec![("JTERM_VIM9_AUTO_GUI".into(), "0".into())]
    } else if interactive {
        prepare_gui()
    } else {
        Vec::new()
    };
    if interactive {
        // OSC 2 and CSI 22;2t / 23;2t are supported by this pane. Also
        // available to explicit jvide --tui when automatic entry is enabled.
        env.push((CAPABILITY.into(), "title-v1".into()));
    }
    env
}
