//! Local shell capabilities. No terminal output can request a GUI editor here.
use jterm_engine::colors::{ColorState, Rgb, TerminalDefaultColors};

const CAPABILITY: &str = "JTERM_JVIDE_TUI";
const BACKGROUND: &str = "JTERM_JVIDE_BACKGROUND";
pub(crate) const PANE_HINTS: &[&str] = &[CAPABILITY, BACKGROUND];

pub(crate) fn shell_environment(
    argv: &[String],
    auto_gui: bool,
    local: bool,
    background: Rgb,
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
        // Match the engine's CSI ?997 report at shell launch, including
        // per-pane RGB overrides. No terminal queries or theme names needed.
        let colors = ColorState::new(TerminalDefaultColors {
            background,
            ..Default::default()
        });
        let scheme = if colors.color_scheme_report() == 2 {
            "light"
        } else {
            "dark"
        };
        env.push((BACKGROUND.into(), scheme.into()));
    }
    env
}
