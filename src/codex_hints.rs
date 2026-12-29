//! Paint-only extension of the focused Codex file reader. Never insert hints
//! into the grid: path capture, selection and mouse reports use the real cells.

#[derive(Debug)]
pub(crate) struct Hint {
    pub row: usize,
    pub col: usize,
    pub text: String,
}

// Keep o and the paged guide visible even in the 20-column zoomed reader.
const LABELS: &[&str] = &[
    "o open",
    "h help",
    "e edit",
    "f folder",
    "x quote",
    "r code",
    "y link",
    "a add",
    "w copy all",
    "^x z zoom",
    "^x c chat",
    "l links",
    "i check",
    "0 copy merged",
    "1–8 copy one",
    "9 merge",
    "n relocate",
    "g drop stale",
    "u drop last",
    "z clear",
    "v actions",
    "t tree",
    "s files",
    "b blame",
    "d diff",
];

/// `line` returns one character per physical cell, including wide continuations.
/// Only read the header and the last five rows, even on a very tall terminal.
pub(crate) fn hints(cols: usize, rows: usize, mut line: impl FnMut(usize) -> String) -> Vec<Hint> {
    if rows < 3 || cols < 20 {
        return vec![];
    }
    let first = rows.saturating_sub(5).max(1);
    let lines: Vec<_> = (first..rows).map(&mut line).collect();
    let Some(copy) = lines
        .iter()
        .rev()
        .take(4)
        .find(|s| s.contains("c copy path"))
    else {
        return vec![];
    };
    let split = copy.rsplit_once('│').map(|(left, _)| left.chars().count());
    let header = line(0);
    let Some(header) = panel(&header, split).filter(|s| s.contains('×')) else {
        return vec![];
    };
    let Some(bottom) = lines
        .iter()
        .map(|s| panel(s, split))
        .collect::<Option<Vec<_>>>()
    else {
        return vec![];
    };
    let Some(gap) = bottom.iter().rposition(|s| s.is_empty()) else {
        return vec![];
    };
    // Match the reader accepted by jterm_core::codex_preview. In particular
    // never advertise shortcuts on the path page, in Find or in the composer.
    let footer = &bottom[gap + 1..];
    let native = footer.join(" ");
    let compact = split.is_none()
        && (20..=24).contains(&cols)
        && header.ends_with(" +  ›")
        && footer == ["esc close", "c copy path …"];
    if !native.contains("c copy path")
        || !(compact || native.contains("p show path"))
        || ["focus sidebar", "hide path", "esc cancel", "enter/q close"]
            .iter()
            .any(|s| native.contains(s))
        || bottom
            .iter()
            .any(|s| s.contains("File changed. Reopen preview."))
        || !(native.starts_with("esc close")
            || native.starts_with("esc clear highlight")
            || native.starts_with("f show in folder")
            || (native.starts_with("c copy path") && native.contains("f show in folder")))
    {
        return vec![];
    }

    let start = split.map_or(1, |x| x + 2);
    let mut labels: Vec<_> = LABELS
        .iter()
        .copied()
        .filter(|label| {
            // Codex can already advertise "o open with…" and "f show in folder".
            let key = match *label {
                "^x z zoom" => "^x z ",
                "^x c chat" => "^x c ",
                _ => label.split_inclusive(' ').next().unwrap(),
            };
            !footer
                .iter()
                .any(|row| row.split(" · ").any(|hint| hint.starts_with(key)))
        })
        .collect();
    let mut result = Vec::new();
    // Use every wrapped row's free suffix. Skip a long label if a shorter
    // one fits and give it another chance on the next row.
    for (i, line) in lines.iter().enumerate().skip(gap) {
        let row = first + i;
        let (col, prefix) = if i == gap {
            (start, "")
        } else {
            (line.trim_end_matches(' ').chars().count() + 1, "· ")
        };
        let mut text = String::new();
        let mut room = cols.saturating_sub(col + 1);
        labels.retain(|label| {
            let sep = if text.is_empty() { prefix } else { " · " };
            let len = sep.chars().count() + label.chars().count();
            if len > room {
                return true;
            }
            text.push_str(sep);
            text.push_str(label);
            room -= len;
            false
        });
        if !text.is_empty() {
            result.push(Hint { row, col, text });
        }
    }
    result
}

fn panel(line: &str, split: Option<usize>) -> Option<&str> {
    let text = if let Some(x) = split {
        let mut chars = line.chars();
        if chars.nth(x)? != '│' {
            return None;
        }
        chars.as_str()
    } else {
        line
    };
    Some(text.strip_prefix(' ').unwrap_or(text).trim_end_matches(' '))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(cols: usize, rows: &[&str]) -> Vec<Hint> {
        hints(cols, rows.len(), |i| rows[i].to_owned())
    }

    #[test]
    fn keeps_native_targets_and_fills_wrapped_footer_rows() {
        // Wide continuations count, and the conversation can contain a divider.
        let rows = [
            "文�│chat│ README.md    ×   +  ›",
            "       │  data",
            "       │    ↓",
            "       │   ",
            "       │ esc close · c copy path · p show path · ↑/↓ read · f3 find · Tab link",
            "       │ ^x [ select    ",
        ];
        let spans = layout(94, &rows);
        assert_eq!(spans.len(), 3);
        assert_eq!((spans[0].row, spans[0].col), (3, 9));
        assert!(spans[0]
            .text
            .starts_with("o open · h help · e edit · f folder"));
        assert_eq!(spans[1].row, 4);
        assert_eq!(spans[1].col, rows[4].chars().count() + 1);
        assert_eq!((spans[2].row, spans[2].col), (5, 21));
        assert!(spans[1].text.starts_with("· "));
        for cols in 80..=320 {
            for h in layout(cols, &rows) {
                assert!(h.col + h.text.chars().count() < cols);
                assert!(rows[h.row].chars().skip(h.col).all(|c| c == ' '));
                assert!(!h.text.ends_with(' '));
            }
        }
    }

    #[test]
    fn zoom_prioritizes_open_and_guide_without_repeating_native_actions() {
        let mut rows = [" hello.rs  ×  +  ›", "", " esc close", " c copy path …"];
        assert_eq!(layout(20, &rows)[0].text, "o open · h help");
        assert!(layout(19, &rows).is_empty());
        assert!(layout(25, &rows).is_empty());
        rows[3] = " c copy path · p show path · o open with… · f show in folder";
        let spans = layout(320, &rows);
        let text = &spans[0].text;
        assert!(!text.contains("o open") && !text.contains("f folder"));
        assert!(
            text.contains("e edit") && text.contains("1–8 copy one") && text.ends_with("d diff")
        );
    }

    #[test]
    fn never_covers_content_or_an_inactive_reader() {
        let mut rows = [
            " file ×",
            " data",
            "",
            " esc close · c copy path · p show path",
            " ↑/↓ read",
        ];
        assert!(!layout(80, &rows).is_empty());
        for last in [
            " ^x s focus sidebar",
            " p/esc hide path",
            " esc cancel",
            " enter/q close",
            " File changed. Reopen preview.",
        ] {
            rows[4] = last;
            assert!(layout(80, &rows).is_empty());
        }
        rows[4] = " ↑/↓ read";
        rows[2] = " more code";
        assert!(layout(80, &rows).is_empty());
        rows[2] = "";
        rows[0] = " chat";
        assert!(layout(80, &rows).is_empty());
    }
}
