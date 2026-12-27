//! Recover logical source lines from a single painted Codex file preview.
//! Numbers establish boundaries in wide panes. In narrow panes require a
//! unique source match. Never put a guessed range or terminal text on the clipboard.
use super::{cached_char_width, gutter, reference, Action, Body, Lines, Path, Preview, Target};
use std::io::Read;
use std::ops::Range;
use std::os::unix::fs::OpenOptionsExt;

const MAX_ROWS: usize = 256;
const MAX_FILE: u64 = 1024 * 1024;
const MAX_COPY: usize = 64 * 1024;

// Codex paints a dim line number only on the first visual row and reverses
// one cell on the first highlighted source line for a column target.
type Style = (bool, bool, bool); // dim, background, inverse

#[derive(Clone, Debug)]
struct Row {
    text: String,
    line: Option<u32>,
    marker: Option<usize>, // byte in painted text
}

#[derive(Clone, Debug, Default)]
pub(super) struct Location {
    rows: Vec<Row>,
    clipped: bool,
    // In a narrow reader keep the unselected rows as evidence only.
    viewport: Option<Viewport>,
    highlight: Option<Range<usize>>,
}

#[derive(Clone, Copy, Debug)]
struct Viewport {
    width: usize,
    scrolled: bool,
    more_below: bool,
}

impl Preview {
    pub(crate) fn notice(&self) -> Option<&'static str> {
        match self.action {
            Action::Quote | Action::Raw | Action::Add if self.location.is_none() => {
                Some("Show highlighted code or widen the preview to show line numbers.")
            }
            _ => None,
        }
    }

    /// Read styles before the reversible path toggle replaces the source.
    pub(crate) fn capture(&mut self, style: impl Fn(usize, usize) -> Option<Style>) -> bool {
        if self.action == Action::EditSelection {
            let left = self.divider.map_or(1, |x| x + 2);
            // Codex uses a colored background or reverse video according to
            // the terminal theme. Verify the selected marker on the live grid.
            return self
                .chooser
                .as_ref()
                .and_then(|choice| style(choice.row, left))
                .is_some_and(|(_, background, inverse)| background || inverse);
        }
        let Some(Body { rows, highlight }) = self.body.take() else {
            return false;
        };
        if self.action.local_only() {
            return true;
        }
        let left = self.divider.map_or(1, |x| x + 2);
        let number = |row, text: &str| {
            gutter(text).filter(|(digits, _)| style(row, left + digits.start).is_some_and(|s| s.0))
        };
        if let Some((row, col)) = self.gutter_click {
            let Some((digits, line)) = rows.get(row - 1).and_then(|s| number(row, s)) else {
                return false;
            };
            if !col.checked_sub(left).is_some_and(|x| digits.contains(&x)) {
                return false;
            }
            self.location = Some(Location::single(line));
            return true;
        }
        let copy = matches!(self.action, Action::Quote | Action::Raw | Action::Add);
        // The 0.179 reader hides the gutter at 40 + digit count cells or
        // fewer (up to 10,000 lines). Only the scroll rail in the first
        // physical row can establish that we are away from the file start.
        let width = super::width(&self.header) - super::overflow_margin(&self.header);
        let on_rail = |text: &str| {
            text.ends_with(['↑', '↓'])
                && self.header.ends_with('›')
                && super::width(text) == width + 1
        };
        let scrolled = rows
            .first()
            .is_some_and(|text| text.ends_with('↑') && on_rail(text));
        let narrow = (copy || scrolled || highlight)
            && self.header.ends_with('›')
            && width <= 45
            && !rows
                .iter()
                .enumerate()
                .any(|(i, s)| number(i + 1, s).is_some());
        let unmarked = narrow && !highlight;
        let contextual = narrow && highlight && rows.len() <= MAX_ROWS;
        let more_below = narrow
            && rows
                .last()
                .is_some_and(|text| text.ends_with('↓') && on_rail(text));
        let mut selected = Location::default();
        let mut first_number = None;
        let mut top_fragment = None;
        let mut indent = 0;
        for (index, text) in rows.into_iter().enumerate() {
            let row = index + 1;
            let line = number(row, &text).map(|(digits, n)| {
                indent = digits.end + 1;
                n
            });
            let source = text.get(indent..).unwrap_or_default();
            // The rail is one column beyond the hide button. A literal
            // arrow elsewhere (for example in a comment) belongs to the source.
            let rail = on_rail(&text);
            // The first painted row may be a continuation. Prefer the
            // next complete numbered line to a guess from that fragment.
            first_number = first_number.or(line);
            if index == 0 && line.is_none() && scrolled && !unmarked {
                top_fragment = Some(Location::fragment(
                    source.trim_end_matches('↑').trim_end_matches(' '),
                ));
            }
            let marked = highlight && style(row, left + indent).is_some_and(|s| s.1);
            if contextual {
                if marked {
                    let range = selected.highlight.get_or_insert(index..index);
                    if range.end != index {
                        // Multiple disjoint highlights do not identify one selection.
                        return true;
                    }
                    range.end += 1;
                }
            } else if !marked && (highlight || (!copy && !unmarked)) {
                if !selected.rows.is_empty() || (!highlight && first_number.is_some()) {
                    break;
                }
                continue;
            }
            // In a numbered viewport, skip an initial wrap and empty
            // space below the last line. Without numbers, keep blank
            // source lines until we can distinguish them from padding.
            if !highlight
                && !unmarked
                && line.is_none()
                && (selected.rows.is_empty() || source.is_empty())
            {
                continue;
            }
            if selected.rows.len() == MAX_ROWS {
                selected.clipped = true;
                break;
            }
            let source = if rail {
                source
                    .strip_suffix(['↑', '↓'])
                    .unwrap_or(source)
                    .trim_end_matches(' ')
            } else {
                source
            };
            let marker = if marked {
                marker(source, left + indent, |x| style(row, x))
            } else {
                None
            };
            selected.rows.push(Row {
                text: source.to_owned(),
                line,
                marker,
            });
        }
        if unmarked || contextual {
            if contextual && selected.highlight.is_none() {
                return true;
            }
            let keep = selected.highlight.as_ref().map_or(0, |range| range.end);
            while selected.rows.len() > keep
                && selected.rows.last().is_some_and(|row| row.text.is_empty())
            {
                selected.rows.pop();
            }
            if unmarked {
                let nonblank = selected
                    .rows
                    .iter()
                    .filter(|row| !row.text.trim().is_empty());
                if nonblank.count() < 2 || (scrolled && selected.rows[0].text.trim().is_empty()) {
                    return true;
                }
            }
            selected.viewport = Some(Viewport {
                width,
                scrolled,
                more_below,
            });
        }
        self.location = if !selected.rows.is_empty() {
            Some(selected)
        } else if copy {
            None
        } else {
            // Without a highlight at the top of a file let Vim restore its mark.
            match first_number {
                Some(1) => None,
                Some(n) => Some(Location::single(n)),
                None => top_fragment,
            }
        };
        true
    }
}

fn marker(text: &str, mut x: usize, style: impl Fn(usize) -> Option<Style>) -> Option<usize> {
    let mut found = None;
    for (byte, ch) in text.char_indices() {
        let cells = cached_char_width(ch);
        if cells != 0 && style(x)?.2 && found.replace(byte).is_some() {
            return None;
        }
        x += cells;
    }
    found
}

pub(super) fn read_source(path: &Path) -> Option<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || !(1..=MAX_FILE).contains(&metadata.len()) {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_FILE + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 == metadata.len()).then_some(text)
}

struct Match {
    lines: Lines,
    column: Option<usize>, // one-based UTF-8 byte column for Vim's cursor()
}

impl Location {
    fn single(line: u32) -> Self {
        Self {
            rows: vec![Row {
                line: Some(line),
                text: String::new(),
                marker: None,
            }],
            ..Self::default()
        }
    }

    fn fragment(text: &str) -> Self {
        Self {
            rows: vec![Row {
                line: None,
                text: text.to_owned(),
                marker: None,
            }],
            ..Self::default()
        }
    }

    pub(super) fn numbers(&self) -> Option<Lines> {
        let first = self.rows.first()?.line?;
        let mut last = first;
        for n in self.rows.iter().skip(1).filter_map(|row| row.line) {
            if n != last + 1 {
                break;
            }
            last = n;
        }
        Some(Lines { first, last })
    }

    pub(super) fn position(&self, path: &Path) -> (Option<Lines>, Option<usize>) {
        let fallback = self.numbers();
        if fallback.is_some() && !self.rows.iter().any(|row| row.marker.is_some()) {
            return (fallback, None);
        }
        let Some(source) = read_source(path) else {
            return (fallback, None);
        };
        if self.viewport.is_some() && self.highlight.is_none() {
            // Use the viewport as context for the first row only. Avoid
            // the prefix fallback when the displayed rows disagree.
            return (self.scroll_anchor(&source), None);
        }
        if let Some(hit) = self.verify(&source) {
            return (Some(hit.lines), hit.column);
        }
        // A clipped first line is still a useful scroll anchor. Do not infer
        // an end line, column or clipboard payload from a prefix.
        let anchor = || {
            let start = self.selection().first()?.text.trim();
            if start.len() < 8 {
                return None;
            }
            let mut hits = source
                .lines()
                .enumerate()
                .filter(|(_, s)| s.trim_start().starts_with(start));
            let (i, _) = hits.next()?;
            hits.next().is_none().then_some(Lines::single(i as u32 + 1))
        };
        (fallback.or_else(anchor), None)
    }

    fn scroll_anchor(&self, source: &str) -> Option<Lines> {
        if self.clipped {
            return None;
        }
        let view = self.viewport.filter(|view| view.scrolled)?;
        // Only a bottom rail can account for an unfinished final wrap.
        // consume() must still prove that the next word could not fit.
        let hit = self.sample().verify_rows(source, view.more_below)?;
        Some(Lines::single(hit.lines.first))
    }

    fn selection(&self) -> &[Row] {
        self.highlight
            .as_ref()
            .map_or(&self.rows, |range| &self.rows[range.clone()])
    }

    fn sample(&self) -> Sample<'_> {
        Sample {
            rows: &self.rows,
            viewport: self.viewport,
            selected: self.highlight.clone().unwrap_or(0..self.rows.len()),
        }
    }

    fn verify(&self, source: &str) -> Option<Match> {
        let selection = self.selection();
        if self.clipped || selection.iter().all(|row| row.text.trim().is_empty()) {
            return None;
        }
        if let Some(range) = &self.highlight {
            // A unique highlight works even when an unrelated line is clipped.
            // For a repeated highlight, require the whole viewport to match.
            let direct = Sample {
                rows: selection,
                viewport: None,
                selected: 0..selection.len(),
            };
            if let Some(hit) = direct.verify_rows(source, false) {
                return Some(hit);
            }
            let mut outside = self.rows[..range.start]
                .iter()
                .chain(&self.rows[range.end..]);
            let view = self.viewport?;
            if !outside.any(|row| !row.text.trim().is_empty())
                || (view.scrolled && self.rows.first()?.text.trim().is_empty())
            {
                return None;
            }
            let partial_context = view.more_below && range.end < self.rows.len();
            return self.sample().verify_rows(source, partial_context);
        }
        self.sample().verify_rows(source, false)
    }

    pub(super) fn copy(&self, path: &Path, action: Action) -> Option<Target> {
        self.payload(&read_source(path)?, path, action)
    }

    pub(super) fn selected(&self, source: &str) -> Option<Lines> {
        Some(self.verify(source)?.lines)
    }

    fn payload(&self, source: &str, path: &Path, action: Action) -> Option<Target> {
        let lines = self.selected(source)?;
        if action == Action::Raw {
            let mut text = code_lines(source, lines)?;
            text.pop();
            return Some(Target::Copy {
                text,
                message: "Source code copied",
            });
        }
        Some(Target::Copy {
            text: quote(source, path, lines)?,
            message: "Markdown code quote copied",
        })
    }
}

// The selected rows are the only part of a verified sample that can become
// a Vim target or clipboard payload. The surrounding rows resolve duplicates.
struct Sample<'a> {
    rows: &'a [Row],
    viewport: Option<Viewport>,
    selected: Range<usize>,
}

impl Sample<'_> {
    fn verify_rows(&self, source: &str, allow_partial_last: bool) -> Option<Match> {
        let first = self.rows.first()?;
        if let Some(n) = first.line {
            return self.match_at(source.lines().skip(n as usize - 1), n, false);
        }
        if self.rows.iter().any(|row| row.line.is_some()) {
            return None;
        }
        // Anchor narrow panes at the first nonblank row. Bound work for
        // repetitive sources, including many identical whitespace lines.
        let pivot = self
            .rows
            .iter()
            .position(|row| !row.text.trim().is_empty())?;
        let needle = self.rows[pivot].text.trim_start();
        let mut starts = source.lines();
        let mut hit = None;
        let mut candidates = 0;
        for (i, line) in source.lines().skip(pivot).enumerate() {
            let candidate = line.trim_start();
            if candidate.starts_with(needle)
                || candidate
                    .split_once('\t')
                    .is_some_and(|(prefix, _)| needle.starts_with(prefix))
            {
                candidates += 1;
                if candidates > 256 {
                    return None;
                }
                if let Some(found) = self.match_at(starts.clone(), i as u32 + 1, allow_partial_last)
                {
                    if hit.replace((found, i as u32 + 1)).is_some() {
                        return None;
                    }
                }
            }
            starts.next();
        }
        let (hit, start) = hit?;
        if let Some(view) = self.viewport {
            if view.scrolled != (start > 1)
                || (view.scrolled && view.possible_continuation(source, &first.text, start))
            {
                return None;
            }
        }
        Some(hit)
    }

    fn match_at<'a>(
        &self,
        mut lines: impl Iterator<Item = &'a str>,
        first: u32,
        allow_partial_last: bool,
    ) -> Option<Match> {
        let numbered = self.rows.first()?.line.is_some();
        let mut last = first;
        let mut selected = Lines::single(first);
        let mut line = lines.next()?;
        let mut rest = line;
        let mut column = None;
        for (i, row) in self.rows.iter().enumerate() {
            let new_line = if numbered {
                row.line.is_some()
            } else {
                rest.is_empty()
            };
            if i > 0 && new_line {
                if !rest.is_empty() {
                    return None;
                }
                last += 1;
                line = lines.next()?;
                rest = line;
            }
            if (i > 0 && !new_line && rest.is_empty()) || row.line.is_some_and(|n| n != last) {
                return None;
            }
            let offset = line.len() - rest.len();
            if i == self.selected.start {
                if offset != 0 {
                    return None;
                }
                selected.first = last;
            }
            let (tail, cursor) = consume(rest, row, self.viewport.map(|view| view.width))?;
            if self.selected.contains(&i) && last == selected.first {
                if let Some(byte) = cursor {
                    column = Some(offset + byte + 1);
                }
            }
            if i + 1 == self.selected.end {
                // An unfinished last line is only ever navigation context.
                let last_row_can_wrap = allow_partial_last && i + 1 == self.rows.len();
                if !tail.is_empty() && !last_row_can_wrap {
                    return None;
                }
                selected.last = last;
            }
            rest = tail;
        }
        (rest.is_empty() || allow_partial_last).then_some(Match {
            lines: selected,
            column,
        })
    }
}

impl Viewport {
    // A unique whole-line match can also be a fragment of a *different*
    // wrapped line. Reject even a possible fragment: ignore horizontal spacing
    // in this veto so tab expansion and whitespace at a wrap cannot hide it.
    fn possible_continuation(self, source: &str, first: &str, matched: u32) -> bool {
        let Some(token) = first.split_ascii_whitespace().max_by_key(|s| s.len()) else {
            return true;
        };
        let ink = first.replace([' ', '\t'], "");
        let mut compact = String::new();
        source.lines().enumerate().any(|(i, line)| {
            // A non-tab glyph never occupies more cells than its UTF-8 bytes.
            if (line.len() <= self.width && !line.contains('\t')) || !line.contains(token) {
                return false;
            }
            let mut x = 0;
            if !line.chars().any(|ch| {
                x += if ch == '\t' {
                    8 - x % 8
                } else {
                    cached_char_width(ch)
                };
                x > self.width
            }) {
                return false;
            }
            // The verified match already accounts for all its indentation.
            // Only subsequent text on that same line could be a second hit.
            let line = if i as u32 + 1 == matched {
                line.trim_start_matches([' ', '\t'])
            } else {
                line
            };
            compact.clear();
            compact.extend(line.chars().skip(1).filter(|ch| !matches!(ch, ' ' | '\t')));
            compact.contains(&ink)
        })
    }
}

// Include the separator before the closing fence. A shorter file must not
// turn an earlier verified range into a silently truncated quotation.
pub(super) fn code_lines(source: &str, Lines { first, last }: Lines) -> Option<String> {
    let mut code = String::new();
    let mut lines = source.lines().skip(first as usize - 1);
    for _ in first..=last {
        let line = lines.next()?;
        if code.len() + line.len() + 1 > MAX_COPY
            || line.chars().any(|c| {
                c != '\t'
                    && (c.is_control()
                        || jterm_core::review_input::is_terminal_visual_spoofing_character(c))
            })
        {
            return None;
        }
        code.push_str(line);
        code.push('\n');
    }
    Some(code)
}

pub(super) fn quote(source: &str, path: &Path, lines: Lines) -> Option<String> {
    let code = code_lines(source, lines)?;
    format_quote(&code, path, lines)
}

pub(super) fn format_quote(code: &str, path: &Path, lines: Lines) -> Option<String> {
    let link = reference(path, Some(lines))?;
    Some(format!("{link}\n\n{}", fenced_code(code, path)))
}

pub(super) fn fenced_code(code: &str, path: &Path) -> String {
    let language = language(path);
    let ticks = code.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(3.max(ticks + 1));
    format!("{fence}{language}\n{code}{fence}")
}

// Compare a visual row, accounting for tab expansion, trimmed padding and
// whitespace dropped at a wrap. Never compare just a substring of the last line.
fn consume<'a>(
    source: &'a str,
    row: &Row,
    unmarked_width: Option<usize>,
) -> Option<(&'a str, Option<usize>)> {
    let mut rest = source;
    let mut painted = row.text.as_str();
    let mut x = 0;
    let mut cursor = None;
    while !painted.is_empty() {
        let ch = rest.chars().next()?;
        let start = row.text.len() - painted.len();
        if ch == '\t' {
            let count = 8 - x % 8;
            painted = painted.strip_prefix(&"        "[..count])?;
            x += count;
        } else {
            painted = painted.strip_prefix(ch)?;
            x += cached_char_width(ch);
        }
        // Every cell of an expanded tab maps to the same byte in the source.
        if row
            .marker
            .is_some_and(|byte| (start..row.text.len() - painted.len()).contains(&byte))
        {
            cursor = Some(source.len() - rest.len());
        }
        rest = &rest[ch.len_utf8()..];
    }
    let tail = rest.trim_start_matches([' ', '\t']);
    if let Some(width) = unmarked_width {
        if x > width {
            return None;
        }
        // With no line numbers or highlight, every proposed continuation
        // must explain the actual screen break. A long line alone is not
        // evidence: an edit may have joined two previously separate lines.
        if !tail.is_empty() {
            if rest.len() == tail.len() {
                // Inside a word, even the next character cannot fit.
                x += cached_char_width(tail.chars().next()?);
            } else {
                // At whitespace, the next word must overflow this row.
                for ch in rest[..rest.len() - tail.len()].chars() {
                    x += if ch == '\t' { 8 - x % 8 } else { 1 };
                }
                for ch in tail.chars().take_while(|ch| !matches!(ch, ' ' | '\t')) {
                    if x > width {
                        break;
                    }
                    x += cached_char_width(ch);
                }
            }
            if x <= width {
                return None;
            }
        }
    }
    Some((tail, cursor))
}

fn language(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if ext.len() > 16 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return String::new();
    }
    let ext = ext.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" => "typescript",
        "py" => "python",
        "sh" => "bash",
        "md" => "markdown",
        _ => return ext,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::super::{position_vim, VimStart};
    use super::*;
    use std::time::Instant;

    // Use the physical layout of the Codex 0.179 reader, with a full-width
    // sidebar, one cell of padding and an optional two-digit gutter.
    fn preview(action: Action, rows: &[&str], highlight: bool) -> Preview {
        Preview {
            started: Instant::now(),
            child: -1,
            foreground: -1,
            chooser: None,
            header: "main.rs ×         +  ›".into(),
            divider: None,
            clicked_tab: None,
            action,
            gutter_click: None,
            location: None,
            body: Some(Body {
                rows: rows.iter().map(|s| s.to_string()).collect(),
                highlight,
            }),
        }
    }

    fn narrow(rows: &[&str]) -> Location {
        let mut p = preview(Action::Quote, rows, true);
        assert!(p.capture(|_, _| Some((false, true, false))));
        p.location.unwrap()
    }

    #[test]
    fn queued_actions_are_bounded_and_never_replay_external_gestures() {
        use super::super::Queue;
        let mut queue = Queue::default();
        for ch in "oefvtsbd".chars() {
            assert!(!queue.push(Action::key(ch).unwrap()));
        }
        assert!(!queue.push(Action::Click {
            row: 0,
            col: 8,
            double: true
        }));
        assert!(queue.is_empty());
        let keys = "aazal0w1xryinhgu"
            .chars()
            .cycle()
            .take(Queue::LIMIT)
            .map(|ch| Action::key(ch).unwrap())
            .collect::<Vec<_>>();
        for &key in &keys {
            assert!(queue.push(key));
        }
        assert!(!queue.push(Action::Clear));
        assert_eq!(queue.len(), Queue::LIMIT);
        for key in keys {
            assert_eq!(queue.pop(), Some(key));
        }
        assert_eq!(queue.pop(), None);
        assert!(queue.push(Action::Add));
    }

    #[test]
    fn wait_for_the_original_focused_panel_not_just_a_path_toggle() {
        use super::super::Resume;
        let mut p = preview(Action::Add, &[], false);
        let header = format!(" {}", p.header);
        let footer = " esc close · c copy path · p show path";
        let mut rows = [
            header.as_str(),
            "",
            " File path",
            "",
            " /tmp/main.rs",
            "",
            " p/esc hide path · c copy path",
        ];
        assert_eq!(p.resume_frame(&rows), Resume::Waiting);
        rows[2] = " fn demo() {}";
        assert_eq!(p.resume_frame(&rows), Resume::Cancel);
        rows[6] = footer;
        assert_eq!(p.resume_frame(&rows), Resume::Ready);
        // A valid frame does not grant permission to a replacement process.
        assert!(!p.can_enqueue(&rows.join("\n"), 99));
        for hint in [
            " ^x s focus sidebar",
            " f3 next · esc cancel",
            " enter/q close",
        ] {
            rows[6] = hint;
            assert_eq!(p.resume_frame(&rows), Resume::Cancel);
        }
        rows[6] = footer;
        rows[0] = " other.rs ×";
        assert_eq!(p.resume_frame(&rows), Resume::Cancel);
        rows[2] = " File path";
        rows[6] = " p/esc hide path · c copy path";
        assert_eq!(p.resume_frame(&rows), Resume::Cancel);
        p.started -= std::time::Duration::from_secs(3);
        assert!(p.action_timed_out());
        assert!(!p.expired());
        assert_eq!(p.restored(&rows.join("\n"), p.child), Resume::Cancel);
        assert_eq!(p.poll_frame(&rows.join("\n")), super::super::Poll::Cancel);
        rows[0] = &header;
        assert_eq!(
            p.poll_frame(&rows.join("\n")),
            super::super::Poll::Restore(None)
        );
        // A partial repaint may complete. An explicit search prompt
        // cancels even the restore-only phase, so no p goes to search.
        rows[6] = "";
        assert_eq!(p.poll_frame(&rows.join("\n")), super::super::Poll::Waiting);
        rows[6] = " esc cancel";
        assert_eq!(p.poll_frame(&rows.join("\n")), super::super::Poll::Cancel);
        p.started -= std::time::Duration::from_secs(3);
        assert!(p.expired());
    }

    #[test]
    fn rapid_add_clear_copy_and_undo_preserve_the_users_last_clipboard_write() {
        use super::super::{collection, Collection, Feedback, Queue};
        let path = Path::new(file!()).canonicalize().unwrap();
        let src = read_source(&path).unwrap();
        let numbered = format!("1 {}", src.lines().next().unwrap());
        let quote = quote(&src, &path, Lines::single(1)).unwrap();
        let link = quote.lines().next().unwrap();
        for (keys, expected, retained) in [
            ("azl", "untouched", false),
            ("azw", "untouched", false),
            ("aauw", "untouched", false),
            ("azaaul", "untouched", false),
            ("azaa", "untouched", true),
            ("alzw", link, false),
            ("awl", link, true),
            ("alwz", quote.as_str(), false),
            ("aziwal", link, true),
        ] {
            let mut queue = Queue::default();
            for key in keys.chars() {
                assert!(queue.push(Action::key(key).unwrap()));
            }
            let mut items = Collection::default();
            let mut clipboard = "untouched".to_owned();
            while let Some(action) = queue.pop() {
                let mut p = preview(action, &[&numbered], true);
                p.foreground = std::process::id() as i32;
                assert!(p.capture(|_, c| Some((c == 1, c >= 3, false))));
                match items.local(&p) {
                    Some(Feedback::Copy { text, .. }) => clipboard = text,
                    Some(Feedback::Notice(_)) => {}
                    None => {
                        let Target::Collect(excerpt) = collection::capture(&p, path.clone()) else {
                            panic!()
                        };
                        items.add(excerpt);
                    }
                }
            }
            assert_eq!(clipboard, expected, "{keys}");
            let mut read = preview(Action::Bundle, &[], false);
            read.foreground = std::process::id() as i32;
            assert_eq!(
                matches!(items.local(&read), Some(Feedback::Copy { .. })),
                retained,
                "{keys}"
            );
        }
    }

    #[test]
    fn additions_wait_for_restore_and_local_commands_need_no_path() {
        use super::super::{collection, Collection, Feedback};

        let path = Path::new(file!()).canonicalize().unwrap();
        let source = read_source(&path).unwrap();
        let mut items = Collection::default();
        let foreground = std::process::id() as i32;
        let local = |items: &mut Collection, action| {
            let mut p = preview(action, &[], false);
            p.foreground = foreground;
            assert!(p.capture(|_, _| panic!("local action should not inspect source cells")));
            items.local(&p).unwrap()
        };
        for (i, line) in source.lines().take(2).enumerate() {
            let numbered = format!("{} {line}", i + 1);
            let mut p = preview(Action::Add, &[&numbered], true);
            p.foreground = foreground;
            assert!(p.capture(|_, c| Some((c == 1, c >= 3, false))));
            assert!(items.local(&p).is_none());
            let Target::Collect(excerpt) = collection::capture(&p, path.clone()) else {
                panic!()
            };
            if i == 0 {
                assert!(matches!(
                    local(&mut items, Action::Bundle),
                    Feedback::Notice(_)
                ));
            }
            items.add(excerpt);
        }
        for action in [Action::Check, Action::Relocate, Action::Prune] {
            assert!(matches!(local(&mut items, action), Feedback::Notice(_)));
        }
        let Feedback::Copy { text, .. } = local(&mut items, Action::Links) else {
            panic!()
        };
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("#L1)\n") && text.ends_with("#L2)"));
        let Feedback::Copy { text, .. } = local(&mut items, Action::Bundle) else {
            panic!()
        };
        assert!(text.contains("#L1)") && text.contains("#L2)"));
        local(&mut items, Action::Undo);
        let Feedback::Copy { text, .. } = local(&mut items, Action::Bundle) else {
            panic!()
        };
        assert_eq!(text, quote(&source, &path, Lines::single(1)).unwrap());
        local(&mut items, Action::Clear);
        assert!(matches!(
            local(&mut items, Action::Bundle),
            Feedback::Notice(_)
        ));
    }

    #[test]
    fn narrow_ranges_disambiguate_repeated_and_blank_rows() {
        let source = "    return\n}\n\n    return\n    // done\n}\n";
        let span = narrow(&["    return", "    // done"]);
        assert_eq!(
            span.verify(source).unwrap().lines,
            Lines { first: 4, last: 5 }
        );
        assert!(narrow(&["    return"]).verify(source).is_none());
        assert!(span.verify(&source.repeat(2)).is_none());
        assert_eq!(
            narrow(&["", "    return"]).verify(source).unwrap().lines,
            Lines { first: 3, last: 4 }
        );
        assert!(narrow(&[""]).verify(source).is_none());
        assert_eq!(
            narrow(&["long wrapped", "row"])
                .verify("long wrapped row")
                .unwrap()
                .lines,
            Lines::single(1)
        );
        let tabbed = "\tother\n".repeat(512) + "\ttarget";
        assert_eq!(
            narrow(&["        target"]).verify(&tabbed).unwrap().lines,
            Lines::single(513)
        );
    }

    #[test]
    fn narrow_repeated_highlights_use_context_but_export_only_the_selection() {
        let source = "old()\n\t界id\nreturn\nnext()\n\t界id\nreturn\nend()";
        let top = format!("{:<22}↑", "next()");
        let rows = [&top[..], "        界id", "return", "end()", "", ""];
        let expected = Lines { first: 5, last: 6 };
        let path = Path::new("/src/main.rs");
        for action in [
            Action::Edit,
            Action::Reference,
            Action::Raw,
            Action::Quote,
            Action::Add,
        ] {
            let mut p = preview(action, &rows, true);
            assert!(p.capture(|r, c| Some((false, r == 2 || r == 3, r == 2 && c == 11))));
            let loc = p.location.unwrap();
            let hit = loc.verify(source).unwrap();
            assert_eq!(hit.lines, expected);
            assert_eq!(hit.column, Some(5));
            if matches!(action, Action::Raw | Action::Quote) {
                let Target::Copy { text, .. } = loc.payload(source, path, action).unwrap() else {
                    panic!()
                };
                if action == Action::Raw {
                    assert_eq!(text, "\t界id\nreturn");
                } else {
                    assert_eq!(text, quote(source, path, expected).unwrap());
                }
            }
            assert!(loc
                .selected(&source.replace("next()", "changed()"))
                .is_none());
            assert!(loc.selected(&format!("{source}\n{source}")).is_none());
        }
    }

    #[test]
    fn context_counts_logical_lines_and_never_extends_a_partial_highlight() {
        let prefix = "a".repeat(22);
        let rows = [prefix.as_str(), "界", "return", "tail"];
        let source = format!("{prefix}界\nreturn\ntail\nreturn");
        let mut p = preview(Action::Raw, &rows, true);
        assert!(p.capture(|r, _| Some((false, r == 3, false))));
        assert_eq!(
            p.location.unwrap().selected(&source),
            Some(Lines::single(2))
        );

        let bottom = format!("{:<22}↓", "long line that wraps");
        let source = "one\nreturn\nlong line that wraps here\nreturn";
        for end in [2, 3] {
            let mut p = preview(Action::Raw, &["one", "return", &bottom], true);
            assert!(p.capture(|r, _| Some((false, (2..=end).contains(&r), false))));
            let got = p.location.unwrap().selected(source);
            assert_eq!(got, (end == 2).then_some(Lines::single(2)));
        }

        let mut p = preview(Action::Raw, &["first", "middle", "last"], true);
        assert!(p.capture(|r, _| Some((false, r != 2, false))));
        assert!(p.location.is_none());
    }

    #[test]
    fn quotes_restore_wrapped_code_and_keep_fences_literal() {
        let rows = [
            " 1 before",
            " 2         let s =",
            "   \"界面```↑\";",
            " 3",
            " 4 end",
            " 5 after",
        ];
        let mut p = preview(Action::Quote, &rows, true);
        assert!(p.capture(|r, c| Some((c == 2, (2..=5).contains(&r) && c >= 4, false))));
        let selected = p.location.unwrap();
        let source = "before\r\n\tlet s = \"界面```↑\";\r\n\r\nend\r\nafter";
        let path = Path::new("/a b/main.rs");
        let code = "\tlet s = \"界面```↑\";\n\nend";
        let text = |action| {
            let Target::Copy { text, .. } = selected.payload(source, path, action).unwrap() else {
                panic!()
            };
            text
        };
        assert_eq!(text(Action::Raw), code);
        assert_eq!(
            text(Action::Quote),
            format!("[main.rs:2-4](/a%20b/main.rs#L2-L4)\n\n````rust\n{code}\n````")
        );
        assert!(selected
            .payload(&source.replace("end", "changed"), path, Action::Quote)
            .is_none());
        assert!(selected
            .payload(&source.replace("end", "end unseen"), path, Action::Raw)
            .is_none());
    }

    #[test]
    fn column_after_wide_text_is_a_vim_byte_offset_not_a_cell_number() {
        let mut p = preview(Action::Edit, &[" 2 fn 界main() {"], true);
        assert!(p.capture(|_, c| Some((c == 2, c >= 4, c == 9))));
        let hit = p.location.unwrap().verify("one\nfn 界main() {").unwrap();
        assert_eq!(hit.column, Some(7));
        let mut args = ["vim", "-N", "--", "/a b/main.rs"]
            .map(str::to_owned)
            .to_vec();
        position_vim(
            &mut args,
            Some(VimStart {
                lines: Some(hit.lines),
                column: hit.column,
                tool: None,
            }),
        );
        assert!(args.iter().any(|arg| arg.contains("call cursor(2,7)")));
        assert_eq!(&args[args.len() - 2..], ["--", "/a b/main.rs"]);
        let mut wrapped = narrow(&["        abc", "xyz"]);
        wrapped.rows[1].marker = Some(1);
        assert_eq!(wrapped.verify("\tabc xyz").unwrap().column, Some(7));
        for cell in 3..=8 {
            let mut p = preview(Action::Edit, &["界      ok"], true);
            assert!(p.capture(|_, c| Some((false, true, c == cell))));
            assert_eq!(
                p.location.unwrap().verify("界\tok").unwrap().column,
                Some(4)
            );
        }
    }

    #[test]
    fn sidebar_guide_cycles_without_taking_over_other_keys() {
        use super::super::{Collection, Feedback};
        let mut items = Collection::default();
        let mut p = preview(Action::Help, &[], false);
        let first = items.local(&p);
        assert!(
            matches!(first, Some(Feedback::Notice(s)) if s.contains("1/4") && s.contains("HTML preview"))
        );
        for page in ["2/4", "3/4", "4/4"] {
            assert!(matches!(items.local(&p), Some(Feedback::Notice(s)) if s.contains(page)));
        }
        assert_eq!(items.local(&p), first);
        p.foreground = 42;
        assert_eq!(items.local(&p), first);
        p.started += std::time::Duration::from_secs(8);
        assert_eq!(items.local(&p), first);
        assert!(items.local(&preview(Action::Open, &[], false)).is_none());
        assert_eq!(items.local(&p), first);
    }

    #[test]
    fn help_and_unavailable_selections_stop_before_the_path_toggle() {
        for (key, action) in [
            ('h', Action::Help),
            ('x', Action::Quote),
            ('r', Action::Raw),
        ] {
            assert_eq!(Action::key(key), Some(action));
            assert_eq!(Action::key(key.to_ascii_uppercase()), None);
            let mut p = preview(action, &["no line numbers"], false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            assert!(matches!(
                super::super::Collection::default().local(&p),
                Some(super::super::Feedback::Notice(_))
            ));
        }
        for ch in "pcjkqm/".chars() {
            assert_eq!(Action::key(ch), None);
        }
        let mut p = preview(Action::Raw, &[" 1 one", " 2 two"], true);
        assert!(p.capture(|_, c| Some((c == 2, false, false))));
        assert!(p.notice().is_some()); // highlight scrolled out of view
    }

    #[test]
    fn unhighlighted_viewport_starts_at_first_complete_numbered_line() {
        let mut p = preview(
            Action::Raw,
            &["   clipped", " 2 two", " 3 three↑", "", ""],
            false,
        );
        assert!(p.capture(|_, c| Some((c == 2, false, false))));
        assert!(p.notice().is_none());
        let loc = p.location.unwrap();
        assert_eq!(
            loc.verify("clipped\ntwo\nthree↑\nfour").unwrap().lines,
            Lines { first: 2, last: 3 }
        );
        assert!(loc.verify("clipped\ntwo\nthree↑ unseen").is_none());
    }

    #[test]
    fn narrow_unmarked_viewport_recovers_wrapping_tabs_and_blank_lines() {
        let bottom = format!("{:<22}↓", "}");
        let rows = [
            "fn demo() {",
            "        let msg =",
            "\"你好\";",
            "",
            &bottom,
            "",
        ];
        let source = "fn demo() {\r\n\tlet msg = \"你好\";\r\n\r\n}\r\n// below";
        let path = Path::new("/src/main.rs");
        let lines = Lines { first: 1, last: 4 };
        for action in [Action::Raw, Action::Quote, Action::Add] {
            let mut p = preview(action, &rows, false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            let loc = p.location.unwrap();
            assert_eq!(loc.selected(source), Some(lines));
            if action != Action::Add {
                let Target::Copy { text, .. } = loc.payload(source, path, action).unwrap() else {
                    panic!()
                };
                if action == Action::Raw {
                    assert_eq!(text, "fn demo() {\n\tlet msg = \"你好\";\n\n}");
                } else {
                    assert_eq!(text, quote(source, path, lines).unwrap());
                }
            }
        }
    }

    #[test]
    fn narrow_unmarked_viewport_requires_a_unique_complete_top_match() {
        let capture = |rows: &[&str]| {
            let mut p = preview(Action::Raw, rows, false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            p.location
        };
        assert!(capture(&["", ""]).is_none());
        assert!(capture(&["one", "", ""]).is_none());
        let top = format!("{:<22}↑", "one");
        assert!(capture(&[&top, "two"])
            .unwrap()
            .selected("one\ntwo")
            .is_none());
        let loc = capture(&["one", "two", "", ""]).unwrap();
        assert_eq!(
            loc.selected("one\ntwo\n"),
            Some(Lines { first: 1, last: 2 })
        );
        for source in [
            "one\ntwo unseen",
            "changed\none\ntwo",
            "one\ntwo\none\ntwo",
            "one\n**two**",
            "one\n\ntwo",
            "one two",
            "one\ttwo",
        ] {
            assert!(loc
                .payload(source, Path::new("/src/main.md"), Action::Raw)
                .is_none());
        }
        let rows = vec!["one"; MAX_ROWS + 1];
        assert!(capture(&rows)
            .unwrap()
            .selected(&"one\n".repeat(MAX_ROWS + 1))
            .is_none());
    }

    #[test]
    fn scrolled_narrow_viewport_copies_only_the_verified_visible_range() {
        let top = format!("{:<22}↑", "        let msg =");
        let bottom = format!("{:<22}↓", "return msg;");
        let rows = [top.as_str(), "\"你好\";", "", bottom.as_str()];
        let source = "before\r\n\tlet msg = \"你好\";\r\n\r\nreturn msg;\r\nafter";
        let path = Path::new("/src/main.rs");
        let span = Lines { first: 2, last: 4 };
        for action in [Action::Quote, Action::Raw, Action::Add] {
            let mut p = preview(action, &rows, false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            let loc = p.location.unwrap();
            assert_eq!(loc.selected(source), Some(span));
            if action != Action::Add {
                let Target::Copy { text, .. } = loc.payload(source, path, action).unwrap() else {
                    panic!()
                };
                if action == Action::Raw {
                    assert_eq!(text, "\tlet msg = \"你好\";\n\nreturn msg;");
                } else {
                    assert_eq!(text, quote(source, path, span).unwrap());
                }
            }
        }
    }

    #[test]
    fn scrolled_collection_verifies_the_file_and_exports_original_line_numbers() {
        use super::super::{collection, Collection, Feedback};
        let path = Path::new(file!()).canonicalize().unwrap();
        let source = read_source(&path).unwrap();
        let index = source
            .lines()
            .position(|s| s.starts_with("const MAX_ROWS:"))
            .unwrap();
        let mut rows = source.lines().skip(index);
        let first = format!("{:<40}↑", rows.next().unwrap());
        let second = rows.next().unwrap();
        let capture = |second: &str| {
            let mut p = preview(Action::Add, &[&first, second], false);
            p.foreground = std::process::id() as i32;
            p.header = format!("{:<39}›", "source.rs ×");
            assert!(p.capture(|_, _| Some((false, false, false))));
            collection::capture(&p, path.clone())
        };
        let Target::Collect(excerpt) = capture(second) else {
            panic!()
        };
        let mut items = Collection::default();
        items.add(excerpt);
        assert!(matches!(capture("changed"), Target::Notice(_)));
        let mut bundle = preview(Action::Bundle, &[], false);
        bundle.foreground = std::process::id() as i32;
        let Some(Feedback::Copy { text, .. }) = items.local(&bundle) else {
            panic!()
        };
        let lines = Lines {
            first: index as u32 + 1,
            last: index as u32 + 2,
        };
        assert_eq!(text, quote(&source, &path, lines).unwrap());
    }

    #[test]
    fn scrolled_narrow_viewport_rejects_fragments_stale_text_and_ambiguous_ranges() {
        let check = |top: &str, source: &str| {
            let mut p = preview(Action::Raw, &[top, "second", "third"], false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            p.location.and_then(|loc| loc.selected(source))
        };
        let top = format!("{:<22}↑", "first");
        let unique = "before\nfirst\nsecond\nthird";
        assert_eq!(check(&top, unique), Some(Lines { first: 2, last: 4 }));
        for source in [
            "first\nsecond\nthird",
            "before\nfirst\nsecond\nthird unseen",
            "before\nfirst second\nthird",
            "before\nfirst\nchanged\nthird",
            "before\nfirst\nsecond\nthird\nfirst\nsecond\nthird",
            // A wrapped continuation can look exactly like a unique whole-line hit.
            "a very long source row first\nsecond\nthird\nfirst\nsecond\nthird",
            "一二三四五六七八九十甲first\nsecond\nthird\nfirst\nsecond\nthird",
            "\t\t\tfirst\nsecond\nthird\nfirst\nsecond\nthird",
        ] {
            assert_eq!(check(&top, source), None, "{source:?}");
        }
        assert_eq!(check("first", unique), None);
        assert_eq!(check("first↑", "before\nfirst↑\nsecond\nthird"), None);
        assert_eq!(
            check(&format!("{:22}↑", ""), "before\n\nsecond\nthird"),
            None
        );
    }

    #[test]
    fn an_unmarked_wrap_must_break_at_the_observed_cell() {
        let check = |rows: &[&str], source: &str| {
            let mut p = preview(Action::Raw, rows, false);
            p.header = "‹  spl….txt ×   wra….txt ×     +  ›".into();
            assert!(p.capture(|_, _| Some((false, false, false))));
            p.location.unwrap().selected(source)
        };
        let a = "A".repeat(10);
        let b = "B".repeat(30);
        let joined = format!("{a}{b}");
        assert_eq!(check(&[&a, &b], &joined), None);
        assert_eq!(
            check(&[&a, &b], &format!("{a}\n{b}")),
            Some(Lines { first: 1, last: 2 })
        );
        let (left, right) = joined.split_at(34);
        assert_eq!(check(&[left, right], &joined), Some(Lines::single(1)));
        let wide = "字".repeat(3);
        let prefix = "a".repeat(33);
        assert_eq!(
            check(&[&prefix, &wide], &format!("{prefix}{wide}")),
            Some(Lines::single(1))
        );
        assert_eq!(
            check(
                &["first", "short enough", "and more after this"],
                "first short enough and more after this"
            ),
            None
        );
    }

    #[test]
    fn narrow_navigation_disambiguates_repeated_lines_without_highlighting_the_viewport() {
        let top = format!("{:<22}↑", "let id = 0;");
        let second = "notify(id);";
        let source = "let id = 0;\nopen(id);\nlet id = 0;\nnotify(id);\nlast();";
        for action in [
            Action::Edit,
            Action::Open,
            Action::Reference,
            Action::Tool(super::super::Tool::Blame),
        ] {
            let mut p = preview(action, &[&top, second, "last();"], false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            let loc = p.location.unwrap();
            assert_eq!(loc.scroll_anchor(source), Some(Lines::single(3)));
        }
        for stale in [
            "let id = 0;\nupdated(id);",
            "first\nlet id = 0;\nnotify(id);\nlet id = 0;\nnotify(id);",
            "first\nlet id = 0;\nnotify(id);\nthis is long enough to wrap let id = 0;",
        ] {
            let mut p = preview(Action::Reference, &[&top, second], false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            assert_eq!(p.location.unwrap().scroll_anchor(stale), None);
        }
    }

    #[test]
    fn only_navigation_can_use_a_proven_final_wrap_as_context() {
        let top = format!("{:<22}↑", "let id = 0;");
        let bottom = format!("{:<22}↓", "let message =");
        let source = "let id = 0;\nopen(id);\nlet id = 0;\nlet message = something_long();";
        let capture = |action, last: &str| {
            let mut p = preview(action, &[&top, last], false);
            assert!(p.capture(|_, _| Some((false, false, false))));
            p.location.unwrap()
        };
        let anchor = capture(Action::Edit, &bottom);
        assert_eq!(anchor.scroll_anchor(source), Some(Lines::single(3)));
        assert_eq!(
            anchor.scroll_anchor("first\nlet id = 0;\nlet message = id;"),
            None
        );
        assert_eq!(
            capture(Action::Reference, "let message =").scroll_anchor(source),
            None
        );
        for action in [Action::Raw, Action::Quote, Action::Add] {
            assert_eq!(capture(action, &bottom).selected(source), None);
        }
    }

    #[test]
    fn scrolled_wrap_does_not_hide_the_first_real_number_or_column_one() {
        let mut p = preview(
            Action::Edit,
            &["   tail               ↑", " 7     indented"],
            false,
        );
        assert!(p.capture(|r, c| Some((r == 2 && c == 2, false, false))));
        assert_eq!(p.location.unwrap().numbers(), Some(Lines::single(7)));
        let mut args = ["vim", "-N", "--", "/tmp/a.rs"].map(str::to_owned).to_vec();
        position_vim(
            &mut args,
            Some(VimStart {
                lines: Some(Lines::single(7)),
                column: Some(1),
                tool: None,
            }),
        );
        assert!(args.iter().any(|arg| arg.contains("call cursor(7,1)")));
    }

    #[test]
    fn unsafe_or_excessive_text_never_becomes_a_clipboard_payload() {
        let path = Path::new("/file.rs");
        for text in [
            "a\u{202e}b",
            "zero\0byte",
            "\x1b[0m",
            &"a".repeat(MAX_COPY + 1),
        ] {
            assert!(narrow(&[text]).payload(text, path, Action::Quote).is_none());
        }
        let overflow = narrow(&vec!["s"; MAX_ROWS + 1]);
        assert!(overflow
            .payload(&"s\n".repeat(MAX_ROWS + 1), path, Action::Raw)
            .is_none());
        assert_eq!(language(Path::new("/a.rs```")), "");
    }
}
