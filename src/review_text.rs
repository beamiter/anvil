//! Byte-bounded escaping for task titles, paths and other untrusted UI text.

use jterm_core::review_input::is_visual_spoofing_character;

/// Make dangerous-to-display code points explicit without retaining their
/// formatting effect. Output is byte-bounded even when each scalar expands to
/// an ASCII `\\u{...}` spelling.
pub(crate) fn visible_bounded(text: &str, max_bytes: usize) -> String {
    let mut visible = String::with_capacity(text.len().min(max_bytes));
    let mut truncated = false;
    for character in text.chars() {
        if !character.is_control() && !is_visual_spoofing_character(character) {
            if character.len_utf8() > max_bytes.saturating_sub(visible.len()) {
                truncated = true;
                break;
            }
            visible.push(character);
            continue;
        }
        let replacement = match character {
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            unsafe_character => &format!("\\u{{{:X}}}", unsafe_character as u32),
        };
        if replacement.len() > max_bytes.saturating_sub(visible.len()) {
            truncated = true;
            break;
        }
        visible.push_str(replacement);
    }
    if truncated && max_bytes >= '…'.len_utf8() {
        while visible.len() > max_bytes - '…'.len_utf8() {
            visible.pop();
        }
        visible.push('…');
    }
    visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_text_preserves_unicode_and_spells_out_terminal_controls() {
        assert_eq!(
            visible_bounded("编译🙂\r\n\t\u{1b}\u{85}\u{00a0}", 64),
            "编译🙂\\r\\n\\t\\u{1B}\\u{85}\\u{A0}"
        );
    }

    #[test]
    fn ellipsis_respects_tiny_budgets_and_complete_utf8_characters() {
        for limit in 0..=2 {
            assert_eq!(visible_bounded("🙂", limit), "");
        }
        assert_eq!(visible_bounded("🙂", 3), "…");
        assert_eq!(visible_bounded("🙂", 4), "🙂");
        assert_eq!(visible_bounded("a界🙂", 4), "a…");
        assert_eq!(visible_bounded("abc\u{202e}", 6), "abc…");
    }

    #[test]
    fn visible_text_escapes_formatting_and_stays_bounded() {
        let shown = visible_bounded("safe\u{202e}\ttext", 64);
        assert_eq!(shown, "safe\\u{202E}\\ttext");
        assert!(visible_bounded(&"\u{202e}".repeat(100), 32).len() <= 32);
    }
}
