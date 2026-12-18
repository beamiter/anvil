//! Pure presentation policy shared by the native GTK views and their tests.
const MAX_ROWS: usize = 256;
const MAX_COLUMNS: usize = 2048;

pub(crate) fn capture_start(cursor_row: i64) -> i64 {
    cursor_row.saturating_sub(MAX_ROWS as i64).max(0)
}

pub(crate) fn bounded_lines(text: &str) -> Vec<String> {
    let lines: Vec<_> = text
        .lines()
        .rev()
        .take(MAX_ROWS)
        .map(|line| line.chars().take(MAX_COLUMNS).collect::<String>())
        .collect();
    lines.into_iter().rev().collect()
}
/// Exclude the pre-launch shell greeting from the projected conversation.
/// Do not discard an assistant response if the first prompt already scrolled
/// beyond the bounded capture. The source document is untouched.
pub(crate) fn split_input(mut lines: Vec<String>) -> (Vec<String>, String) {
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let tail = lines.pop().unwrap_or_default();
    if let Some(first) = lines.iter().position(|row| {
        let line = row.trim_start();
        line.starts_with("› ")
            || line.starts_with("❯ ")
            || line.starts_with("• ")
            || line.starts_with("◦ ")
            || line.starts_with("● ")
    }) {
        lines.drain(..first);
    }
    (lines, tail)
}

pub(crate) fn show_summary(groups: usize, blocked: bool, raw: bool) -> bool {
    groups > 0 && !blocked && !raw
}
pub(crate) fn can_send(ready: bool, running: bool, approval: bool) -> bool {
    ready && !running && !approval
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approvals_and_raw_choice_leave_original_terminal_visible() {
        assert!(show_summary(1, false, false));
        assert!(!show_summary(1, true, false));
        assert!(!show_summary(1, false, true));
        assert!(!show_summary(0, false, false));
    }
    #[test]
    fn prompt_is_not_an_assistant_message() {
        let (lines, tail) = split_input(bounded_lines(
            "welcome\n$ codex\n› inspect\n• Ran ls\n  └ ok\n› next",
        ));
        assert_eq!(lines, ["› inspect", "• Ran ls", "  └ ok"]);
        assert_eq!(tail, "› next");
        let (rows, _) = split_input(bounded_lines("• Earlier answer\n› more\n› next"));
        assert_eq!(rows, ["• Earlier answer", "› more"]);
    }

    #[test]
    fn short_sessions_start_at_retained_row_zero() {
        assert_eq!(capture_start(7), 0);
        assert_eq!(capture_start(256), 0);
        assert_eq!(capture_start(300), 44);
    }

    #[test]
    fn capture_is_bounded_preserves_unicode_and_recent_order() {
        let text = (0..300)
            .map(|i| format!("{i} {}", "界".repeat(3000)))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = bounded_lines(&text);
        assert_eq!(lines.len(), 256);
        assert!(lines[0].starts_with("44 "));
        assert!(lines[255].starts_with("299 "));
        assert!(lines.iter().all(|line| line.chars().count() <= 2048));
        assert!(lines.iter().all(|line| line.ends_with('界')));
    }
    #[test]
    fn messages_wait_for_handshake_idle_and_approval_resolution() {
        assert!(can_send(true, false, false));
        assert!(!can_send(false, false, false));
        assert!(!can_send(true, true, false));
        assert!(!can_send(true, false, true));
    }
}
