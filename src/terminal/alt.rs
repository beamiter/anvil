//! Regression fixtures for trimming captured pager frames.

/// Pager chrome that should never appear in the recorded block.
pub(crate) fn is_pager_chrome_line(line: &str) -> bool {
    matches!(line.trim(), ":" | "(END)" | "END")
}

/// Trim a raw frame down to its meaningful content: drop trailing whitespace,
/// pager status lines, and leading/trailing blank rows. Returns `""` for frames
/// that are still mid-render (`...skipping...`).
pub(crate) fn normalize_pager_snapshot(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.trim_end().to_string())
        .filter(|line| !is_pager_chrome_line(line))
        .collect();

    if lines
        .iter()
        .any(|line| line.trim().contains("...skipping..."))
    {
        return String::new();
    }

    let first = lines.iter().position(|line| !line.trim().is_empty());
    let last = lines.iter().rposition(|line| !line.trim().is_empty());

    match (first, last) {
        (Some(start), Some(end)) if start <= end => lines[start..=end].join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_pager_snapshot;

    #[test]
    fn filters_less_status_lines() {
        let snapshot = normalize_pager_snapshot("\ncommit a\nAuthor: me\n:\n");
        assert_eq!(snapshot, "commit a\nAuthor: me");
    }

    #[test]
    fn drops_mid_render_skipping_frames() {
        // `less` paints `...skipping...` on the next status line while it is
        // still emitting the new page; a snapshot taken at that instant is
        // partial and would otherwise pollute the recorded block.
        let snapshot =
            normalize_pager_snapshot("commit a\nAuthor: me\n:...skipping...\ncommit b\n");
        assert_eq!(snapshot, "");
    }
}
