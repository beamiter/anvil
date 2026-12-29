//! Display-only guard for JVide's title-v1 OSC labels. Check before the
//! shared title cleaner strips controls, and never inspect custom tab names.
//! A matching label does not identify an editor, a session or a local path.

// A shell title carries only whether there are unsaved file edits.
pub(crate) fn shell(label: &str) -> Option<bool> {
    match label {
        "JVide [SH]" => Some(false),
        "JVide [SH*]" => Some(true),
        _ => None,
    }
}

// [+] marks edits here, [*] edits elsewhere and [RO] a read-only file.
// [E] and [W] refer to terminal diagnostics for the foreground file.
pub(crate) fn parts(label: &str) -> Option<(&'static str, &str)> {
    if let Some(name) = label.strip_prefix("JVide [+] · ") {
        Some(("[+] ", name))
    } else if let Some(name) = label.strip_prefix("JVide [*] · ") {
        Some(("[*] ", name))
    } else if let Some(name) = label.strip_prefix("JVide [RO] · ") {
        Some(("[RO] ", name))
    } else if let Some(name) = label.strip_prefix("JVide [E] · ") {
        Some(("[E] ", name))
    } else if let Some(name) = label.strip_prefix("JVide [W] · ") {
        Some(("[W] ", name))
    } else {
        Some(("", label.strip_prefix("JVide · ")?))
    }
}

pub(crate) fn for_display(reported: &str) -> &str {
    if shell(reported).is_some() {
        return reported;
    }
    // Never accept a filename or command after a shell marker. Reject
    // lookalikes that could become a marker when the host cleans the title.
    let mut visible = reported
        .chars()
        .filter(|c| {
            !c.is_control() && !jterm_core::review_input::is_terminal_visual_spoofing_character(*c)
        })
        .skip_while(|c| c.is_whitespace());
    if "JVide [SH".chars().all(|c| visible.next() == Some(c)) {
        return "JVide";
    }
    let Some((_, name)) = parts(reported.trim_start()) else {
        return reported;
    };
    if public_file(name) {
        reported
    } else {
        "JVide"
    }
}

// Match the basename policy in JVide/config/core/terminal_title.vim.
// Count Unicode scalars, including combining marks, not UTF-8 bytes.
pub(crate) fn public_file(name: &str) -> bool {
    if name.chars().take(49).count() > 48
        || name.contains('/')
        || name.chars().any(|ch| {
            ch.is_control()
                || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
                || matches!(ch, '\u{fffc}'..='\u{ffff}' | '\u{e0000}'..)
        })
    {
        return false;
    }
    let name = name.trim();
    !name.is_empty()
        && !name.starts_with('.')
        && !["credentials", "id_rsa", "id_ed25519"]
            .iter()
            .any(|private| name.eq_ignore_ascii_case(private))
        && !name.rsplit_once('.').is_some_and(|(_, extension)| {
            ["key", "pem", "p12", "pfx", "kdbx"]
                .iter()
                .any(|private| extension.eq_ignore_ascii_case(private))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_titles_never_carry_a_payload() {
        for (title, dirty) in [("JVide [SH]", false), ("JVide [SH*]", true)] {
            assert_eq!(shell(title), Some(dirty));
            assert_eq!(parts(title), None);
            assert_eq!(for_display(title), title);
        }
        for title in [
            "JVide [SH] · main.rs",
            "JVide [SH*] /private/key",
            "JVide [SH+] · .env",
            "JVide [SH**]",
            " JVide [SH]",
            "JVide [SH*] ",
            "JVide [S\u{202e}H]",
            "JVide [SH]\ncommand",
        ] {
            assert_eq!(shell(title), None);
            assert_eq!(for_display(title), "JVide");
        }
        for title in ["JVide [sh]", "Job JVide [SH]", "JVide · [SH]"] {
            assert_eq!(shell(title), None);
            assert_eq!(for_display(title), title);
        }
    }

    #[test]
    fn markers_require_the_exact_public_format() {
        assert_eq!(parts("JVide [RO] · 预览.rs"), Some(("[RO] ", "预览.rs")));
        assert_eq!(parts("JVide [E] · 预览.rs"), Some(("[E] ", "预览.rs")));
        assert_eq!(parts("JVide [W] · 预览.rs"), Some(("[W] ", "预览.rs")));
        for other in [
            "JVide [ro] · file",
            "JVide [RO+] · file",
            "JVide [RO] file",
            "JVide [e] · file",
            "JVide [w] · file",
            "JVide [EW] · file",
            "JVide [+] [E] · file",
            "JVide [W] [RO] · file",
            "JVide [E] file",
        ] {
            assert_eq!(parts(other), None);
        }
    }

    #[test]
    fn only_invalid_jvide_filenames_lose_their_name_and_marker() {
        for prefix in [
            "JVide · ",
            "JVide [+] · ",
            "JVide [*] · ",
            "JVide [RO] · ",
            "JVide [E] · ",
            "JVide [W] · ",
        ] {
            for name in [
                "",
                " ",
                ".env",
                " .hidden",
                "dir/name",
                "Id_Rsa",
                "ID_ED25519",
                "Credentials",
                "a.key",
                "cert.PEM ",
                "a.p12",
                "a.pFx",
                "a.kdbx",
                "x\n.py",
                "x\u{202e}.py",
                "x\u{200b}.py",
                "x\u{fff9}.py",
                &"文".repeat(49),
            ] {
                assert_eq!(for_display(&format!("{prefix}{name}")), "JVide");
            }
            for name in [
                "结算 明细.py",
                "Cafe\u{301}.rs",
                "key",
                "cert.pem.txt",
                &"文".repeat(48),
            ] {
                let label = format!("{prefix}{name}");
                assert_eq!(for_display(&label), label);
            }
        }
        for other in [
            "",
            "JVide",
            "shell · .env",
            "build JVide · id_rsa",
            "~/dir/name",
        ] {
            assert_eq!(for_display(other), other);
        }
    }
}
