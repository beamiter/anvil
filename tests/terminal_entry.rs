//! Exercise the Block launcher and shell integration with the shared terminal engine.
#[allow(unused_imports, dead_code)]
#[path = "../src/keybindings.rs"]
mod keybindings;
#[allow(dead_code)]
#[path = "../src/block_view/onboarding.rs"]
mod onboarding;
#[path = "../vendor/welcome_scene.rs"]
mod welcome_scene;

#[path = "../src/jvide_tab.rs"]
mod jvide_tab;
#[path = "../src/jvide_title.rs"]
mod jvide_title;
#[path = "../src/terminal_vim.rs"]
mod terminal_vim;

#[test]
fn terminal_vim_is_local_and_independent_of_the_gui_shim() {
    use terminal_vim::shell_environment;
    let interactive = ["/bin/bash".into(), "-il".into()];
    let disable = ("JTERM_VIM9_AUTO_GUI".to_owned(), "0".to_owned());
    let title = ("JTERM_JVIDE_TUI".to_owned(), "title-v1".to_owned());
    let background = ("JTERM_JVIDE_BACKGROUND".to_owned(), "light".to_owned());
    let paper = (249, 248, 246);
    assert_eq!(
        terminal_vim::PANE_HINTS,
        [title.0.as_str(), background.0.as_str()]
    );
    let shim = ("JTERM_VIM9_FRONTEND".to_owned(), "/bin/host".to_owned());
    assert_eq!(
        shell_environment(&interactive, false, true, paper, || unreachable!()),
        [disable.clone(), title.clone(), background.clone()]
    );
    assert_eq!(
        shell_environment(&interactive, true, true, paper, || vec![shim.clone()]),
        [shim, title.clone(), background.clone()]
    );
    for argv in [
        interactive.to_vec(),
        vec!["jsh".into(), "--session".into(), "7".into()],
        vec![
            "/bin/bash".into(),
            "-ic".into(),
            jterm_core::vim9::VIM9_SHELL_EXEC.into(),
            "/usr/bin/jsh".into(),
        ],
    ] {
        // Explicit --tui still works when automatic entry cannot be prepared.
        assert_eq!(
            shell_environment(&argv, true, true, paper, Vec::new),
            [title.clone(), background.clone()]
        );
    }
    for (argv, local) in [
        (interactive.to_vec(), false),
        (vec!["ssh".into(), "example".into()], true),
        (vec!["sh".into(), "-c".into(), "pwd".into()], true),
        (vec!["vim".into(), "file".into()], true),
    ] {
        assert!(shell_environment(&argv, true, local, paper, || unreachable!()).is_empty());
        assert_eq!(
            shell_environment(&argv, false, local, paper, || unreachable!()),
            std::slice::from_ref(&disable)
        );
    }
}

#[test]
fn jvide_background_matches_the_terminal_color_report() {
    use jterm_engine::{colors::TerminalDefaultColors, terminal::Terminal};
    let argv = ["bash".to_owned()];
    for (rgb, scheme, report) in [
        ((127, 127, 127), "dark", b"\x1b[?997;1n"),
        ((128, 128, 128), "light", b"\x1b[?997;2n"),
        ((0, 190, 0), "light", b"\x1b[?997;2n"),
        ((255, 0, 255), "dark", b"\x1b[?997;1n"),
    ] {
        let mut pane = Terminal::new(2, 8).unwrap();
        pane.set_color_defaults(TerminalDefaultColors {
            background: rgb,
            ..Default::default()
        });
        assert_eq!(pane.feed(b"\x1b[?996n").unwrap(), report);
        let vim = terminal_vim::shell_environment(&argv, false, true, rgb, || unreachable!());
        assert!(vim.contains(&("JTERM_JVIDE_BACKGROUND".into(), scheme.into())));
    }
}

#[test]
fn jvide_title_masks_only_the_display_label() {
    let mut pane = jterm_engine::terminal::Terminal::new(5, 20).unwrap();
    pane.enable_window_updates();
    for (raw, display) in [
        ("JVide · 结算.py", "JVide · 结算.py"),
        ("JVide [+] · id_ed25519", "JVide"),
        ("JVide · client.PEM", "JVide"),
        ("JVide [+] · 结算.py", "JVide [+] · 结算.py"),
        ("JVide [*] · 预览.py", "JVide [*] · 预览.py"),
        ("JVide [*] · credentials", "JVide"),
        ("JVide [RO] · 参考.py", "JVide [RO] · 参考.py"),
        ("JVide [RO] · client.key", "JVide"),
        ("JVide [RO] · dir/name", "JVide"),
        ("JVide [E] · 源码.rs", "JVide [E] · 源码.rs"),
        ("JVide [W] · 源码.rs", "JVide [W] · 源码.rs"),
        ("JVide [E] · credentials", "JVide"),
        ("JVide [W] · client.pem", "JVide"),
        ("JVide [E+] · 结算.rs", "JVide [E+] · 结算.rs"),
        ("JVide [W*] · 参考.rs", "JVide [W*] · 参考.rs"),
        ("JVide [W+] · .env", "JVide"),
        ("JVide [E*] · id_rsa", "JVide"),
        ("JVide [SH]", "JVide [SH]"),
        ("JVide [SH*]", "JVide [SH*]"),
        ("JVide [SH] · .env", "JVide"),
        ("JVide [SH*] /tmp/key", "JVide"),
        ("Shell", "Shell"),
    ] {
        let osc = format!("\x1b]2;{raw}\x07");
        assert!(pane.feed(osc.as_bytes()).unwrap().is_empty());
        let reported = pane.take_window_updates().title.unwrap();
        assert_eq!(reported, raw);
        assert_eq!(jvide_title::for_display(&reported), display);
    }
}

#[test]
fn jvide_title_is_temporary_even_when_pty_reads_split_utf8() {
    use jterm_engine::terminal::Terminal;
    let mut pane = Terminal::new(5, 20).unwrap();
    pane.enable_window_updates();
    pane.feed(b"\x1b[?1004h").unwrap();
    for (bytes, title) in [
        ("\x1b]2;Shell\x07", "Shell"),
        ("\x1b[?1049h\x1b[22;2t\x1b[22;2t\x1b]2;JVide\x07", "JVide"),
        ("\x1b]2;JVide · 项目.rs\x07", "JVide · 项目.rs"),
        ("\x1b]2;JVide [+] · 项目.rs\x07", "JVide [+] · 项目.rs"),
        ("\x1b]2;JVide [*] · 预览.rs\x07", "JVide [*] · 预览.rs"),
        ("\x1b]2;JVide [RO] · 预览.rs\x07", "JVide [RO] · 预览.rs"),
        ("\x1b]2;JVide [E] · 预览.rs\x07", "JVide [E] · 预览.rs"),
        ("\x1b]2;JVide [E+] · 预览.rs\x07", "JVide [E+] · 预览.rs"),
        ("\x1b]2;JVide [W*] · 预览.rs\x07", "JVide [W*] · 预览.rs"),
        ("\x1b]2;JVide [W] · 预览.rs\x07", "JVide [W] · 预览.rs"),
        ("\x1b]2;JVide [SH]\x07", "JVide [SH]"),
        ("\x1b]2;JVide [SH*]\x07", "JVide [SH*]"),
        ("\x1b]2;JVide [+] · 项目.rs\x07", "JVide [+] · 项目.rs"),
        // :! can set a new title. Rebuild the editor's pair from the outer
        // shell title so neither the next excursion nor exit inherits it.
        ("\x1b[23;2t\x1b[?1049l", "Shell"),
        ("\x1b]2;child\x07", "child"),
        ("\x1b[?1049h\x1b[23;2t\x1b[22;2t\x1b[22;2t", "Shell"),
        ("\x1b]2;JVide · 项目.rs\x07", "JVide · 项目.rs"),
        ("\x1b[23;2t\x1b[23;2t\x1b[?1049l", "Shell"),
    ] {
        for byte in bytes.as_bytes() {
            assert!(pane.feed(&[*byte]).unwrap().is_empty());
        }
        let changes = pane.take_window_updates();
        assert!(!changes.bell);
        assert_eq!(changes.title.as_deref(), Some(title));
        assert_eq!(pane.encode_focus(false), Some(&b"\x1b[O"[..]));
        assert_eq!(pane.encode_focus(true), Some(&b"\x1b[I"[..]));
    }
    pane.feed(b"\x1b[?1004l").unwrap();
    assert_eq!(pane.encode_focus(false), None);
}
