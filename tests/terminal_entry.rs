//! Exercise the Block launcher and shell integration with the shared terminal engine.
#[allow(unused_imports, dead_code)]
#[path = "../src/keybindings.rs"]
mod keybindings;
#[allow(dead_code)]
#[path = "../src/block_view/onboarding.rs"]
mod onboarding;
#[path = "../vendor/welcome_scene.rs"]
mod welcome_scene;

#[path = "../src/terminal_vim.rs"]
mod terminal_vim;

#[test]
fn terminal_vim_is_local_and_independent_of_the_gui_shim() {
    use terminal_vim::shell_environment;
    let interactive = ["/bin/bash".into(), "-il".into()];
    let disable = ("JTERM_VIM9_AUTO_GUI".to_owned(), "0".to_owned());
    let title = ("JTERM_JVIDE_TUI".to_owned(), "title-v1".to_owned());
    let shim = ("JTERM_VIM9_FRONTEND".to_owned(), "/bin/host".to_owned());
    assert_eq!(
        shell_environment(&interactive, false, true, || unreachable!()),
        [disable.clone(), title.clone()]
    );
    assert_eq!(
        shell_environment(&interactive, true, true, || vec![shim.clone()]),
        [shim, title.clone()]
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
            shell_environment(&argv, true, true, Vec::new),
            [title.clone()]
        );
    }
    for (argv, local) in [
        (interactive.to_vec(), false),
        (vec!["ssh".into(), "example".into()], true),
        (vec!["sh".into(), "-c".into(), "pwd".into()], true),
        (vec!["vim".into(), "file".into()], true),
    ] {
        assert!(shell_environment(&argv, true, local, || unreachable!()).is_empty());
        assert_eq!(
            shell_environment(&argv, false, local, || unreachable!()),
            [disable.clone()]
        );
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
