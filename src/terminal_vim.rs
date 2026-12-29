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

// Block mode can append a session ID after shell_environment has
// recognized the owned Bash-to-jsh wrapper. Recheck the original argv.
pub(crate) fn interactive_child(argv: &[String]) -> bool {
    let source = match argv {
        [_, mode, _, _, flag, id] if mode == "-ic" && flag == "--session" && !id.is_empty() => {
            &argv[..4]
        }
        _ => argv,
    };
    jterm_core::vim9::shell_argv_eligible(source)
}

// A fresh local PTY is outside the launching editor or multiplexer.
// Match the exact names removed by JVide's new-window launcher, keeping
// SSH sessions, per-child overrides and similarly named settings intact.
pub(crate) fn detach_parent<T>(
    block: &mut Vec<T>,
    extra: &[(&str, &str)],
    bytes: impl Fn(&T) -> &[u8],
) {
    const SSH: &[&[u8]] = &[b"SSH_CLIENT=", b"SSH_TTY=", b"SSH_CONNECTION="];
    if !extra.contains(&(CAPABILITY, "title-v1")) {
        return;
    }
    if block.iter().any(|entry| {
        let value = bytes(entry);
        SSH.iter()
            .any(|&prefix| value.starts_with(prefix) && value.len() > prefix.len())
    }) {
        return;
    }
    block.retain(|entry| {
        let key = bytes(entry)
            .split(|b| *b == b'=')
            .next()
            .unwrap_or_default();
        !matches!(
            key,
            b"VIM_TERMINAL"
                | b"VIM_SERVERNAME"
                | b"NVIM"
                | b"TMUX"
                | b"TMUX_PANE"
                | b"STY"
                | b"ZELLIJ"
                | b"ZELLIJ_SESSION_NAME"
        ) || extra.iter().any(|(name, _)| name.as_bytes() == key)
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_suffix_only_admits_the_owned_bootstrap() {
        let mut args = [
            "bash",
            "-ic",
            jterm_core::vim9::VIM9_SHELL_EXEC,
            "jsh",
            "--session",
            "7",
        ]
        .map(str::to_owned);
        assert!(super::interactive_child(&args));
        args[2] = "echo script".into();
        assert!(!super::interactive_child(&args));
    }

    #[test]
    fn fresh_shell_detaches_only_inherited_pty_markers() {
        let mut block = vec![
            "TMUX=session",
            "TMUX_PANE=%1",
            "TMUX_PLUGIN=keep",
            "STY=screen",
            "VIM_TERMINAL=901",
            "VIM_SERVERNAME=parent",
            "NVIM=override",
            "NVIM_APPNAME=keep",
            "ZELLIJ=0",
            "ZELLIJ_SESSION_NAME=outer",
            "ZELLIJ_CONFIG_DIR=/config",
            "SSH_TTY=",
        ];
        let extra = [("JTERM_JVIDE_TUI", "title-v1"), ("NVIM", "override")];
        let untouched = block.clone();
        super::detach_parent(&mut block, &[], |s| s.as_bytes());
        assert_eq!(block, untouched);
        let mut remote = block.clone();
        remote.push("SSH_CONNECTION=remote");
        let before = remote.clone();
        super::detach_parent(&mut remote, &extra, |s| s.as_bytes());
        assert_eq!(remote, before);
        super::detach_parent(&mut block, &extra, |s| s.as_bytes());
        assert_eq!(
            block,
            [
                "TMUX_PLUGIN=keep",
                "NVIM=override",
                "NVIM_APPNAME=keep",
                "ZELLIJ_CONFIG_DIR=/config",
                "SSH_TTY="
            ]
        );
    }
}
