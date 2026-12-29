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

// + marks edits here, * edits elsewhere and RO a read-only file.
// E and W refer to terminal diagnostics for the foreground file.
// Match complete markers only. A filename can itself contain a separator.
pub(crate) fn parts(label: &str) -> Option<(&'static str, &str)> {
    const MARKS: &[&str] = &[
        "", "[+] ", "[*] ", "[RO] ", "[E] ", "[W] ", "[E+] ", "[E*] ", "[W+] ", "[W*] ",
    ];
    let tail = label.strip_prefix("JVide ")?;
    MARKS.iter().find_map(|&mark| {
        let file = tail.strip_prefix(mark)?.strip_prefix("· ")?;
        Some((mark, file))
    })
}

pub(crate) fn for_display(reported: &str) -> &str {
    if shell(reported).is_some() {
        return reported;
    }
    if let Some((_, name)) = parts(reported) {
        return if public_file(name) { reported } else { "JVide" };
    }
    // OSC titles can retain bidi marks that the tab cleaner removes later.
    // An inline sanitizer may already have replaced them with U+FFFD.
    // Never let either path turn a malformed prefix into a JVide status.
    let mut visible = reported
        .chars()
        .filter(|c| {
            *c != char::REPLACEMENT_CHARACTER
                && !c.is_control()
                && !jterm_core::review_input::is_terminal_visual_spoofing_character(*c)
        })
        .skip_while(|c| c.is_whitespace());
    if !"JVide ".chars().all(|c| visible.next() == Some(c)) {
        return reported;
    }
    // Inspect only the longest possible prefix. Shell markers never accept
    // a filename or a command, even when the marker itself is well formed.
    let mut prefix = String::from("JVide ");
    prefix.extend(visible.take("[RO] · ".chars().count()));
    if prefix.starts_with("JVide [SH") || parts(&prefix).is_some() {
        "JVide"
    } else {
        reported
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
        for mark in ["[E+] ", "[E*] ", "[W+] ", "[W*] "] {
            let title = format!("JVide {mark}· 订单 · [E].rs");
            assert_eq!(parts(&title), Some((mark, "订单 · [E].rs")));
            assert_eq!(for_display(&title), title);
        }
        for other in [
            "JVide [ro] · file",
            "JVide [RO+] · file",
            "JVide [RO] file",
            "JVide [e] · file",
            "JVide [w] · file",
            "JVide [EW] · file",
            "JVide [E+*] · file",
            "JVide [+E] · file",
            "JVide [w*] · file",
            "JVide [W *] · file",
            "JVide [E+]· file",
            "JVide [+] [E] · file",
            "JVide [W] [RO] · file",
            "JVide [E] file",
        ] {
            assert_eq!(parts(other), None);
        }
    }

    #[test]
    fn cleaning_a_title_cannot_create_a_status_prefix() {
        for prefix in [
            "JVide · ",
            "JVide [+] · ",
            "JVide [*] · ",
            "JVide [RO] · ",
            "JVide [E] · ",
            "JVide [W] · ",
            "JVide [E+] · ",
            "JVide [E*] · ",
            "JVide [W+] · ",
            "JVide [W*] · ",
            "JVide [SH] · ",
            "JVide [SH*] · ",
        ] {
            for (at, _) in prefix.char_indices() {
                for hidden in [
                    '\u{202e}',
                    '\u{200b}',
                    '\u{fff9}',
                    char::REPLACEMENT_CHARACTER,
                ] {
                    let mut title = format!("{prefix}.env");
                    title.insert(at, hidden);
                    assert_eq!(for_display(&title), "JVide", "{title:?}");
                }
            }
        }
        for title in ["JVide [\u{200b}W] · app.rs", "JVide [E]\n · id_rsa"] {
            assert_eq!(for_display(title), "JVide");
        }
        for other in ["shell [\u{202e}E] · .env", "JVide [\u{202e}e] · script"] {
            assert_eq!(for_display(other), other);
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
            "JVide [E+] · ",
            "JVide [E*] · ",
            "JVide [W+] · ",
            "JVide [W*] · ",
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
