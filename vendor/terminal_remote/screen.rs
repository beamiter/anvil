// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! Only send the actual grid and bounded physical history. Never serialize
//! PTY output, OSC metadata, hyperlinks, the clipboard or concealed cells.
use super::wire::{
    unsafe_character, Frame, Input, Key, Reply, Run, HISTORY, MAX_COLS, MAX_ROWS, MAX_RUNS,
    MAX_TEXT,
};
use jterm_engine::{
    frame::{CellFrame, CellGrapheme, Screen},
    input::{
        encode_kitty_disambiguated_key, encode_kitty_named_press, legacy_backspace_sequence,
        legacy_function_key_sequence, xterm_encode_modify_other_keys, Key as EngineKey, KittyKey,
        Modifiers,
    },
    native_rich_text::NativeRichRow,
    native_terminal::NativeTerminal,
    retained_history::RetainedHistory,
    terminal::{BracketedPasteFraming, Terminal},
    Color, ScrollbackLine, TerminalCell, UnderlineStyle,
};
use std::hash::{DefaultHasher, Hash, Hasher};

#[path = "codex.rs"]
mod codex;

#[path = "history.rs"]
mod history;

const INVERSE: u8 = 4;
const UNDERLINE: u8 = 8;
const CURSOR: u8 = 16;

fn invisible_space(bg: i32, style: u8) -> bool {
    bg == -1 && style & (CURSOR | INVERSE | UNDERLINE) == 0
}

fn color(c: Color) -> i32 {
    if let Color::Rgb(r, g, b) = c {
        i32::from_be_bytes([1, r, g, b])
    } else {
        c.palette_index().map_or(-1, i32::from)
    }
}

// DECSCNM swaps the default colors and the black/white palette pairs.
// Explicit colors (including RGB) otherwise keep their roles.
fn reverse_color(index: i32) -> i32 {
    match index {
        0 | 7 | 8 | 15 => index ^ 7,
        _ => index,
    }
}

struct Builder {
    frame: Frame,
    reverse: bool,
    text_left: usize,
    runs_left: usize,
}

impl Builder {
    fn new(cols: usize, alternate: bool, reverse: bool) -> Self {
        Self {
            frame: Frame {
                rows: Vec::new(),
                alternate,
                cols: cols.min(MAX_COLS),
                revision: String::new(),
                generation: 0,
                writable: false,
                clipped: cols > MAX_COLS,
                history: 0,
                history_cursor: String::new(),
                codex: None,
            },
            reverse,
            text_left: MAX_TEXT,
            runs_left: MAX_RUNS,
        }
    }

    // Continuing the final styled run costs nothing. When a new style
    // no longer fits, collapse to plain text but preserve the cursor.
    fn run<'a>(&mut self, line: &'a mut Vec<Run>, mut paint: (i32, i32, u8)) -> &'a mut String {
        let last = line.last().map(|r| (r.1, r.2, r.3));
        if last != Some(paint) {
            if self.runs_left == 0 {
                let plain = (-1, -1, paint.2 & CURSOR);
                self.frame.clipped |= paint != plain;
                paint = plain;
            } else {
                self.runs_left -= 1;
            }
            if last != Some(paint) {
                line.push(Run(String::new(), paint.0, paint.1, paint.2));
            }
        }
        &mut line.last_mut().unwrap().0
    }

    // Common shell and log rows need at most one run. Prove the whole row
    // is plain before allocating or consuming either budget. Even an ASCII
    // head (including a space) can have a retained multi-scalar cluster.
    fn push_plain(
        &mut self,
        cells: &[TerminalCell],
        mut has_cluster: impl FnMut(usize) -> bool,
    ) -> bool {
        if self.reverse || cells.len() > MAX_COLS || cells.len() > self.text_left {
            return false;
        }
        let mut end = 0;
        for (i, cell) in cells.iter().enumerate() {
            if !cell.flags.is_plain_text()
                || cell.foreground != Color::Default
                || cell.background != Color::Default
                || !matches!(cell.character, ' '..='~')
                || has_cluster(i)
            {
                return false;
            }
            if cell.character != ' ' {
                end = i + 1;
            }
        }
        let mut line = Vec::with_capacity(usize::from(end != 0));
        if end != 0 {
            self.text_left -= end;
            let text = self.run(&mut line, (-1, -1, 0));
            text.reserve_exact(end);
            text.extend(cells[..end].iter().map(|cell| cell.character));
        }
        self.frame.rows.push(line);
        true
    }

    // Work from the live bottom upwards. A large history or very decorated
    // older row cannot displace the most recent prompt. Drop decoration before
    // truncating text and keep the cursor at the physical grapheme head.
    fn push<'a>(
        &mut self,
        cells: impl Iterator<Item = CellGrapheme<'a>>,
        cursor: Option<usize>,
    ) -> bool {
        let mut line: Vec<Run> = Vec::new();
        let mut spaces = 0;
        let mut complete = true;
        for glyph in cells.take(MAX_COLS) {
            if glyph.column + glyph.cells.len() > MAX_COLS {
                self.frame.clipped = true;
                break;
            }
            let cell = &glyph.cells[0];
            let concealed = glyph.cells.iter().any(|cell| cell.flags.concealed());
            let text = if concealed {
                if glyph.cells.len() == 2 {
                    "  "
                } else {
                    " "
                }
            } else {
                glyph.text()
            };
            let block = cursor
                .is_some_and(|c| (glyph.column..glyph.column + glyph.cells.len()).contains(&c));
            let (mut fg, mut bg, mut style) = if concealed {
                (-1, -1, 0)
            } else {
                (
                    color(cell.foreground),
                    color(cell.background),
                    u8::from(cell.flags.bold())
                        | (u8::from(cell.flags.dim()) << 1)
                        | (u8::from(cell.flags.inverse()) << 2)
                        | (u8::from(cell.flags.underline() != UnderlineStyle::None) << 3)
                        | (u8::from(cell.flags.italic()) << 5),
                )
            };
            if self.reverse {
                // v1 swaps the two defaults only for inverse runs. Pre-swap
                // explicit colors so the browser paints them on the right side.
                (fg, bg) = (reverse_color(bg), reverse_color(fg));
                style ^= INVERSE;
            }
            if block {
                style |= CURSOR;
            }

            // Defer invisible padding. Never allocate or charge the frame's
            // byte/run budgets for the unpainted tail of a sparse row.
            let plain_gap = invisible_space(bg, style);
            if plain_gap && matches!(text, " " | "  ") {
                spaces += text.len();
                continue;
            }
            let Some(left) = self.text_left.checked_sub(spaces + text.len()) else {
                self.frame.clipped = true;
                complete = false;
                break;
            };
            self.text_left = left;
            let paint = (fg, bg, style);
            if spaces != 0 {
                let gap = if plain_gap { paint } else { (-1, -1, 0) };
                self.run(&mut line, gap)
                    .extend(std::iter::repeat_n(' ', spaces));
                spaces = 0;
            }
            let out = self.run(&mut line, paint);
            for c in text.chars() {
                out.push(if unsafe_character(c) { ' ' } else { c });
            }
        }
        self.frame.rows.push(line);
        complete
    }

    #[allow(dead_code)]
    fn native_grid(vt: &NativeTerminal) -> Option<Self> {
        let screen = &vt.screen;
        let grid = &screen.grid;
        let mut b = Builder::new(
            grid.cols(),
            screen.use_alt_buffer,
            vt.protocol.modes().contains(&5),
        );
        b.frame.clipped |= grid.rows() > MAX_ROWS;
        for row in (0..grid.rows()).rev().take(MAX_ROWS) {
            let cursor = (row == screen.cursor_row && vt.protocol.modes().contains(&25))
                .then_some(screen.cursor_col);
            if cursor.is_none()
                && grid.row_slice(row).is_some_and(|cells| {
                    b.push_plain(cells, |col| {
                        NativeRichRow::live_cluster(grid, row, col).is_some()
                    })
                })
            {
                continue;
            }
            let Ok(live) = NativeRichRow::live(grid, row, grid.cols()) else {
                return None;
            };
            b.push(live.graphemes(), cursor);
        }
        Some(b)
    }

    fn result(mut self) -> Reply {
        self.frame.rows.reverse();
        Reply::Frame { frame: self.frame }
    }
}

impl Frame {
    // A completed card has no live cursor. Remove the resulting padding,
    // keeping backgrounds, underlines and reversed blank regions intact.
    #[allow(dead_code)] // Only GTK captures completed cards.
    pub(crate) fn into_card_rows(mut self) -> Vec<Vec<Run>> {
        for row in &mut self.rows {
            for run in row.iter_mut() {
                run.3 &= !CURSOR;
            }
            while let Some(Run(text, _, bg, style)) = row.last_mut() {
                if !invisible_space(*bg, *style) {
                    break;
                }
                text.truncate(text.trim_end_matches(' ').len());
                if !text.is_empty() {
                    break;
                }
                row.pop();
            }
        }
        while self.rows.last().is_some_and(Vec::is_empty) {
            self.rows.pop();
        }
        self.rows
    }

    pub(super) fn finish(mut self, known: &str) -> Reply {
        // This is a cache validator, never an identity or authorization token.
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        self.revision = format!("{:016x}", hash.finish());
        debug_assert!(self.valid());
        if known == self.revision {
            Reply::Unchanged
        } else {
            Reply::Frame { frame: self }
        }
    }
}

impl Reply {
    #[allow(dead_code)] // GTK and Aether use hosted frames.
    pub(crate) fn hosted(frame: &CellFrame) -> Self {
        Self::hosted_with_history(frame, None)
    }

    pub(crate) fn hosted_with_history(frame: &CellFrame, terminal: Option<&Terminal>) -> Self {
        let mut b = Builder::new(
            frame.cols(),
            frame.stamp().screen == Screen::Alternate,
            frame.reverse_video(),
        );
        let cursor = frame.cursor();
        b.frame.clipped |= frame.rows().len() > MAX_ROWS;
        for row in (0..frame.rows().len()).rev().take(MAX_ROWS) {
            let caret = (cursor.visible && row == cursor.row).then_some(cursor.col);
            if caret.is_none()
                && frame.row_clusters(row).next().is_none()
                && b.push_plain(&frame.rows()[row].cells, |_| false)
            {
                continue;
            }
            b.push(frame.row_graphemes(row), caret);
        }
        if let Some(t) = terminal.filter(|_| !b.frame.alternate) {
            let count = t
                .history_rows()
                .min(HISTORY)
                .min(MAX_ROWS - b.frame.rows.len());
            if count > 0 {
                if let Ok(page) = t.history_page(0, count) {
                    b.hosted_rows(&page);
                } else {
                    b.frame.clipped = true;
                }
            }
            b.frame.hosted_cursor(t.history_extent(), b.reverse);
        }
        b.result()
    }

    #[allow(dead_code)] // Ember and Frost own a native grid.
    pub(crate) fn native(
        vt: &NativeTerminal,
        history: &RetainedHistory<ScrollbackLine>,
        cursor: Option<&str>,
    ) -> Self {
        let screen = &vt.screen;
        if let Some(cursor) = cursor {
            return if screen.use_alt_buffer {
                Self::Expired
            } else {
                Self::native_history(&screen.grid, history, cursor)
            };
        }
        let Some(mut b) = Builder::native_grid(vt) else {
            return Self::Busy;
        };
        let grid = &screen.grid;
        if !screen.use_alt_buffer {
            b.native_rows(
                grid,
                history,
                history.len() + grid.rows().saturating_sub(MAX_ROWS),
                HISTORY.min(MAX_ROWS - b.frame.rows.len()),
                0,
            );
        }
        b.result()
    }

    pub(crate) fn admitted(success: bool) -> Self {
        if success {
            Self::Accepted
        } else {
            Self::Busy
        }
    }
}

impl Key {
    fn event(self) -> (&'static str, bool, bool) {
        use Key::*;
        let name = match self {
            Enter => "Enter",
            Backspace => "Backspace",
            Tab | BackTab => "Tab",
            Escape => "Escape",
            Delete => "Delete",
            Up => "ArrowUp",
            Down => "ArrowDown",
            Left => "ArrowLeft",
            Right => "ArrowRight",
            Home => "Home",
            End => "End",
            PageUp => "PageUp",
            PageDown => "PageDown",
            CtrlA => "a",
            CtrlC => "c",
            CtrlD => "d",
            CtrlE => "e",
            CtrlK => "k",
            CtrlL => "l",
            CtrlR => "r",
            CtrlU => "u",
            CtrlW => "w",
            CtrlZ => "z",
        };
        (name, matches!(self, BackTab), name.len() == 1)
    }
}

impl Input {
    #[allow(dead_code)]
    pub(crate) fn is_submission(&self) -> bool {
        matches!(self, Self::Text { submit: true, .. })
    }

    #[allow(dead_code)]
    pub(crate) fn is_codex_action(&self) -> bool {
        matches!(self, Self::Codex { .. })
    }

    /// A single queue admission includes the optional explicit submit.
    /// No user-supplied escape or control byte can reach this encoder.
    pub(crate) fn encode(
        &self,
        mut encode: impl FnMut(&str, Option<char>, Modifiers) -> Option<Vec<u8>>,
        codex_framing: impl FnOnce() -> Option<BracketedPasteFraming>,
    ) -> Option<Vec<u8>> {
        if !self.valid() {
            return None;
        }
        let mut key = |name: &str, shift, ctrl| {
            encode(
                name,
                None,
                Modifiers {
                    shift,
                    ctrl,
                    ..Default::default()
                },
            )
        };
        match self {
            Self::Text { text, submit } => {
                // Codex treats a rapid run of ordinary keystrokes, including
                // Enter, as a multiline paste. Delimit only the submitted
                // text when the foreground client requests bracketed paste.
                // Keep Enter outside the markers in the same queue item.
                let mut out = Vec::with_capacity(text.len() + 20);
                if let Some(markers) = submit.then(codex_framing).flatten() {
                    out.extend_from_slice(markers.opening());
                    out.extend_from_slice(text.as_bytes());
                    out.extend_from_slice(markers.closing());
                } else {
                    out.extend_from_slice(text.as_bytes());
                }
                if *submit {
                    out.extend(key("Enter", false, false)?);
                }
                (out.len() <= jterm_engine::terminal::MAX_INPUT_BYTES).then_some(out)
            }
            Self::Key { key: k } => {
                let (name, shift, ctrl) = k.event();
                key(name, shift, ctrl)
            }
            Self::Chord {
                key,
                shift,
                alt,
                ctrl,
            } => {
                let name = super::wire::chord_name(key, *shift)?;
                let base = (key.len() == 1).then(|| key.as_bytes()[0] as char);
                encode(
                    name,
                    base,
                    Modifiers {
                        shift: *shift,
                        alt: *alt,
                        ctrl: *ctrl,
                        ..Default::default()
                    },
                )
            }
            Self::Codex { action } => {
                use super::wire::CodexAction;
                let markers = codex_framing()?;
                match action {
                    CodexAction::Transcript => key("t", false, true),
                    CodexAction::Inspect => key("F4", false, false),
                    CodexAction::Find => key("F3", false, false),
                    CodexAction::Warnings => key("F2", false, false),
                    CodexAction::Latest => key("Escape", false, false),
                    CodexAction::Slash => Some(vec![b'/']),
                    CodexAction::Mention => Some(vec![b'@']),
                    CodexAction::Paste { text, submit } => {
                        let mut out = Vec::with_capacity(text.len() + 24);
                        out.extend_from_slice(markers.opening());
                        out.extend_from_slice(text.as_bytes());
                        out.extend_from_slice(markers.closing());
                        if *submit {
                            out.extend(key("Enter", false, false)?);
                        }
                        (out.len() <= jterm_engine::terminal::MAX_INPUT_BYTES).then_some(out)
                    }
                    // Pointer actions also need a fresh owner-side projection.
                    CodexAction::Toggle { .. } | CodexAction::Scroll { .. } => None,
                }
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn hosted_bytes(
        &self,
        terminal: &Terminal,
        is_codex: impl FnOnce() -> bool,
    ) -> Option<Vec<u8>> {
        if self.needs_view() {
            self.check_hosted_view(terminal)?;
        }
        if let Some(action) = self.pointer_action() {
            terminal.bracketed_paste_framing().filter(|_| is_codex())?;
            return Self::hosted_pointer(terminal, action);
        }
        self.encode(
            |name, base, m| {
                terminal
                    .encode_key_with_base(name, base, m.shift, m.alt, m.ctrl)
                    .ok()
            },
            || terminal.bracketed_paste_framing().filter(|_| is_codex()),
        )
    }

    #[allow(dead_code)]
    pub(crate) fn native_bytes(
        &self,
        terminal: &NativeTerminal,
        codex_framing: impl FnOnce() -> Option<BracketedPasteFraming>,
    ) -> Option<Vec<u8>> {
        if self.needs_view() {
            self.check_native_view(terminal)?;
        }
        if let Some(action) = self.pointer_action() {
            codex_framing()?;
            return Self::native_pointer(terminal, action);
        }
        let protocol = &terminal.protocol;
        let keys = NativeKeys {
            application: protocol.modes().contains(&1),
            backarrow: protocol.modes().contains(&67),
            flags: protocol.keyboard_enhancement_flags(),
            modify: protocol.xterm_modify_other_keys(),
            format: protocol.xterm_format_other_keys(),
        };
        keys.input(self, codex_framing)
    }

    #[allow(dead_code)]
    pub(crate) fn legacy_key(
        name: &str,
        base: Option<char>,
        modifiers: Modifiers,
    ) -> Option<Vec<u8>> {
        NativeKeys::default().key(name, base, modifiers)
    }
}

/// The native renderers own a VT state instead of a hosted Terminal. Use
/// the same negotiated protocol order for the phone's finite set of keys.
#[derive(Clone, Copy, Default)]
struct NativeKeys {
    application: bool,
    backarrow: bool,
    flags: u16,
    modify: u16,
    format: u16,
}

impl NativeKeys {
    fn input(
        self,
        input: &Input,
        codex_framing: impl FnOnce() -> Option<BracketedPasteFraming>,
    ) -> Option<Vec<u8>> {
        input.encode(
            |name, base, modifiers| self.key(name, base, modifiers),
            codex_framing,
        )
    }

    fn key(self, name: &str, base: Option<char>, modifiers: Modifiers) -> Option<Vec<u8>> {
        let key = Terminal::key_from_name(name).ok()?;
        let Modifiers {
            shift, alt, ctrl, ..
        } = modifiers;
        if let Some(bytes) = encode_kitty_named_press(key, modifiers, self.flags) {
            return Some(bytes);
        }
        if let EngineKey::Character(ch) = key {
            let kitty = if ch == ' ' {
                KittyKey::Space
            } else {
                KittyKey::Unicode(base.unwrap_or_else(|| ch.to_ascii_lowercase()))
            };
            if let Some(bytes) = encode_kitty_disambiguated_key(kitty, modifiers, self.flags as u8)
            {
                return Some(bytes);
            }
        }
        if let Some(seq) = legacy_function_key_sequence(key, modifiers, self.application) {
            return Some(seq.as_bytes().to_vec());
        }
        // Native renderers expose the VT protocol without a hosted Terminal.
        // Match Terminal::encode_key_with_base for the phone's ASCII layout.
        let backspace = legacy_backspace_sequence(self.backarrow, ctrl).as_bytes()[0];
        let (ch, report) = match key {
            EngineKey::Enter => ('\r', true),
            EngineKey::Tab => ('\t', !alt && ctrl && (!shift || self.modify >= 2)),
            EngineKey::Escape => ('\x1b', !alt && self.modify >= 2),
            EngineKey::Backspace if !alt => (backspace as char, shift && self.modify >= 2),
            EngineKey::Backspace => ('\x7f', false),
            EngineKey::Character(c) => (
                c,
                c == ' ' && self.flags == 0 && shift && !ctrl && !alt && self.modify >= 2,
            ),
            _ => return None,
        };
        let legacy = !alt && matches!(key, EngineKey::Backspace | EngineKey::Escape);
        if self.modify != 0 && (report || ((ctrl || alt) && !legacy)) {
            let force = report
                || (ctrl && self.modify == 1 && (ch == '?' || ctrl_ascii(ch).is_ascii_graphic()));
            let level = if force { 2 } else { self.modify };
            if let Some(seq) =
                xterm_encode_modify_other_keys(key, modifiers, level, self.format, false, Some(ch))
            {
                return Some(seq.into_bytes());
            }
        }
        let mut bytes = match key {
            EngineKey::Enter => vec![13],
            EngineKey::Escape if !alt || (!ctrl && !shift) => vec![27],
            EngineKey::Backspace if !alt || !shift => vec![backspace],
            EngineKey::Tab if !alt || !ctrl => {
                if shift {
                    b"\x1b[Z".to_vec()
                } else {
                    vec![9]
                }
            }
            EngineKey::Character(c) if ctrl => vec![ctrl_ascii(c)],
            EngineKey::Character(c) => vec![c as u8],
            _ => return None,
        };
        if alt {
            bytes.insert(0, 27);
        }
        Some(bytes)
    }
}

fn ctrl_ascii(c: char) -> u8 {
    match c {
        '@' | '`' | ' ' | '2' => 0,
        'a'..='z' | 'A'..='Z' => c as u8 & 31,
        '[' | '{' | '3' => 27,
        '\\' | '|' | '4' => 28,
        ']' | '}' | '5' => 29,
        '^' | '~' | '6' => 30,
        '_' | '/' | '7' => 31,
        '?' | '8' => 127,
        _ => c as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::MAX_INPUT_TEXT;
    use super::*;

    fn grapheme_reference(frame: &CellFrame) -> Reply {
        let mut b = Builder::new(
            frame.cols(),
            frame.stamp().screen == Screen::Alternate,
            frame.reverse_video(),
        );
        let cursor = frame.cursor();
        b.frame.clipped |= frame.rows().len() > MAX_ROWS;
        for row in (0..frame.rows().len()).rev().take(MAX_ROWS) {
            b.push(
                frame.row_graphemes(row),
                (cursor.visible && row == cursor.row).then_some(cursor.col),
            );
        }
        b.result()
    }

    #[test]
    fn plain_rows_and_complex_fallbacks_preserve_the_projection() {
        let mut t = Terminal::new(8, 80).unwrap();
        t.enable_grapheme_clusters();
        t.feed(
            concat!(
                "  ASCII printed spaces   \r\n\r\n",
                "e\u{301}   \r\n",
                "plain\x1b[8mSECRET\x1b[0m!\r\n",
                "\x1b[31mred\x1b[0m\x1b[44m  \x1b[0m\r\n",
                "宽字  \r\n",
                "cursor   "
            )
            .as_bytes(),
        )
        .unwrap();
        for mode in [b"\x1b[?5l", b"\x1b[?5h"] {
            t.feed(mode).unwrap();
            let f = t.frame().unwrap();
            let actual = serde_json::to_string(&Reply::hosted(&f)).unwrap();
            assert_eq!(
                actual,
                serde_json::to_string(&grapheme_reference(&f)).unwrap()
            );
            assert!(!actual.contains("SECRET"));
            assert!(actual.contains("e\u{301}"));
        }
    }

    #[test]
    fn plain_row_preflight_never_spends_a_partial_budget() {
        let mut cells = [TerminalCell::default(); 8];
        cells[0].character = 'X';
        let mut b = Builder::new(8, false, false);
        b.runs_left = 1;
        b.text_left = 7;
        assert!(!b.push_plain(&cells, |_| false));
        b.text_left = 8;
        assert!(!b.push_plain(&cells, |col| col == 7));
        cells[7].flags.set_concealed(true);
        assert!(!b.push_plain(&cells, |_| false));
        cells[7].flags.set_concealed(false);
        cells[7].character = '\x7f';
        assert!(!b.push_plain(&cells, |_| false));
        assert!(b.frame.rows.is_empty());
        assert_eq!((b.text_left, b.runs_left, b.frame.clipped), (8, 1, false));
        cells[7].character = ' ';
        assert!(b.push_plain(&cells, |_| false));
        assert_eq!(b.frame.rows[0][0].0, "X");
        assert_eq!((b.text_left, b.runs_left, b.frame.clipped), (7, 0, false));
    }

    #[test]
    #[ignore = "manual release profile comparison, not a timing assertion"]
    fn compare_plain_projection() {
        use std::hint::black_box;
        use std::time::Instant;
        let mut t = Terminal::new(96, 240).unwrap();
        for width in [14, 220] {
            t.feed(b"\x1b[2J\x1b[H").unwrap();
            t.feed(vec!["A".repeat(width); 96].join("\r\n").as_bytes())
                .unwrap();
            let frame = t.frame().unwrap();
            for (name, project) in [
                ("graphemes", grapheme_reference as fn(&CellFrame) -> Reply),
                ("optimized", Reply::hosted),
            ] {
                let mut samples = [0; 7];
                for sample in &mut samples {
                    let start = Instant::now();
                    for _ in 0..50 {
                        let Reply::Frame { frame } = project(black_box(&frame)) else {
                            panic!()
                        };
                        black_box(frame.finish(""));
                    }
                    *sample = start.elapsed().as_nanos() / 50;
                }
                samples.sort_unstable();
                eprintln!(
                    "{name} 96x240 filled={width} median {} ns/frame",
                    samples[3]
                );
            }
        }
    }

    #[test]
    fn chords_match_the_hosted_keyboard_in_each_mode() {
        let names = [
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "insert",
            "delete",
            "page_up",
            "page_down",
            "backspace",
            "enter",
            "escape",
            "tab",
            "space",
            "f1",
            "f2",
            "f3",
            "f4",
            "f5",
            "f6",
            "f7",
            "f8",
            "f9",
            "f10",
            "f11",
            "f12",
        ];
        let keys: Vec<String> = names
            .iter()
            .map(|s| s.to_string())
            .chain(
                "abcdefghijklmnopqrstuvwxyz`1234567890-=[]\\;',./"
                    .chars()
                    .map(|c| c.to_string()),
            )
            .collect();
        for (setup, native) in [
            ("", NativeKeys::default()),
            (
                "\x1b[?1h\x1b[?67h",
                NativeKeys {
                    application: true,
                    backarrow: true,
                    ..Default::default()
                },
            ),
            (
                "\x1b[>4;1m",
                NativeKeys {
                    modify: 1,
                    ..Default::default()
                },
            ),
            (
                "\x1b[>4;2m",
                NativeKeys {
                    modify: 2,
                    ..Default::default()
                },
            ),
            (
                "\x1b[>4;2m\x1b[>4;1f",
                NativeKeys {
                    modify: 2,
                    format: 1,
                    ..Default::default()
                },
            ),
            (
                "\x1b[>1u",
                NativeKeys {
                    flags: 1,
                    ..Default::default()
                },
            ),
            (
                "\x1b[>9u",
                NativeKeys {
                    flags: 9,
                    ..Default::default()
                },
            ),
            (
                "\x1b[>31u",
                NativeKeys {
                    flags: 31,
                    ..Default::default()
                },
            ),
        ] {
            let mut hosted = Terminal::new(8, 80).unwrap();
            hosted.enable_native_keyboard_reporting();
            hosted.feed(setup.as_bytes()).unwrap();
            for key in &keys {
                for mask in 0..8 {
                    let input = Input::Chord {
                        key: key.clone(),
                        shift: mask & 1 != 0,
                        alt: mask & 2 != 0,
                        ctrl: mask & 4 != 0,
                    };
                    assert!(input.valid());
                    let actual = native.input(&input, || unreachable!());
                    assert_eq!(
                        actual,
                        input.hosted_bytes(&hosted, || unreachable!()),
                        "{setup:?} {key} {mask}"
                    );
                    if setup.is_empty() && key == "left" && mask == 1 {
                        assert_eq!(actual.unwrap(), b"\x1b[1;2D");
                    }
                }
            }
        }
    }

    #[test]
    fn native_named_keys_and_submission() {
        let application = NativeKeys {
            application: true,
            ..Default::default()
        };
        let plain = NativeKeys::default();
        let press =
            |keys: NativeKeys, key| keys.input(&Input::Key { key }, || unreachable!()).unwrap();
        assert_eq!(press(application, Key::Up), b"\x1bOA");
        assert_eq!(press(plain, Key::Up), b"\x1b[A");
        assert_eq!(press(application, Key::CtrlC), [3]);
        assert_eq!(press(plain, Key::BackTab), b"\x1b[Z");
        let kitty = NativeKeys {
            flags: 9,
            ..Default::default()
        };
        assert_eq!(press(kitty, Key::CtrlC), b"\x1b[99;5u");
        assert_eq!(press(kitty, Key::Enter), b"\x1b[13u");
        let xterm = NativeKeys {
            modify: 2,
            ..Default::default()
        };
        assert_eq!(press(xterm, Key::CtrlC), b"\x1b[27;5;99~");
        assert_eq!(
            press(NativeKeys { format: 1, ..xterm }, Key::CtrlC),
            b"\x1b[99;5u"
        );
        let text = Input::Text {
            text: "中文".into(),
            submit: true,
        };
        assert_eq!(
            application.input(&text, || None).unwrap(),
            "中文\r".as_bytes()
        );
        let boundary = Input::Text {
            text: "a".repeat(MAX_INPUT_TEXT),
            submit: true,
        };
        for flags in 0..=31 {
            for mode in [None, Some(BracketedPasteFraming::SevenBit)] {
                let bytes = NativeKeys {
                    flags,
                    ..Default::default()
                }
                .input(&boundary, || mode)
                .unwrap();
                assert!(bytes.len() > MAX_INPUT_TEXT);
                assert!(bytes.len() <= jterm_engine::terminal::MAX_INPUT_BYTES);
            }
        }
    }

    #[test]
    fn explicit_codex_paste_preserves_lines_in_one_verified_admission() {
        use super::super::wire::CodexAction;
        for submit in [true, false] {
            let item = Input::Codex {
                action: CodexAction::Paste {
                    text: "说明\n\tlet a=1;".into(),
                    submit,
                },
            };
            let keys = NativeKeys::default();
            assert!(keys.input(&item, || None).is_none());
            let bytes = keys
                .input(&item, || Some(BracketedPasteFraming::SevenBit))
                .unwrap();
            let enter = if submit { "\r" } else { "" };
            assert_eq!(
                bytes,
                format!("\x1b[200~说明\n\tlet a=1;\x1b[201~{enter}").as_bytes()
            );
        }
    }

    #[test]
    fn codex_submission_delimits_only_text_and_only_on_opt_in() {
        let mut terminal = Terminal::new(4, 80).unwrap();
        let text = |value: &str, submit| Input::Text {
            text: value.into(),
            submit,
        };
        let message = text("手机实测 123", true);
        let raw = "手机实测 123\r".as_bytes();
        let delimited = "\x1b[200~手机实测 123\x1b[201~\r".as_bytes();
        assert_eq!(
            message.hosted_bytes(&terminal, || unreachable!()).unwrap(),
            raw
        );
        terminal.feed(b"\x1b[?2004h").unwrap();
        assert_eq!(message.hosted_bytes(&terminal, || false).unwrap(), raw);
        assert_eq!(message.hosted_bytes(&terminal, || true).unwrap(), delimited);
        assert_eq!(
            NativeKeys::default()
                .input(&message, || Some(BracketedPasteFraming::SevenBit))
                .unwrap(),
            delimited
        );
        assert_eq!(
            text("只输入", false)
                .hosted_bytes(&terminal, || unreachable!())
                .unwrap(),
            "只输入".as_bytes()
        );
        for invalid in ["\x1b[201~", "\r", "\n", "\u{9b}201~"] {
            assert!(text(invalid, true)
                .hosted_bytes(&terminal, || unreachable!())
                .is_none());
        }
    }
    #[test]
    fn output_is_projected_before_leaving_the_owner() {
        let mut terminal = Terminal::new(4, 80).unwrap();
        terminal.enable_grapheme_clusters();
        terminal
            .feed(
                "真e\u{301}\x1b[8mSECRET隐藏\x1b[0m!\x1b]8;;https://private.invalid\x07X"
                    .as_bytes(),
            )
            .unwrap();
        let reply = Reply::hosted(&terminal.frame().unwrap());
        let serialized = serde_json::to_string(&reply).unwrap();
        assert!(
            !serialized.contains("SECRET")
                && !serialized.contains("隐藏")
                && !serialized.contains("private.invalid")
        );
        let Reply::Frame { frame } = reply else {
            panic!()
        };
        let row: String = frame.rows[0].iter().map(|run| run.0.as_str()).collect();
        assert!(row.starts_with("真e\u{301}          !X"), "{row:?}");
    }

    #[test]
    fn padding_never_displaces_older_text_or_carries_cursor_paint() {
        let mut t = Terminal::new(3, 80).unwrap();
        t.feed(b"old\r\nnow  ").unwrap();
        let frame = t.frame().unwrap();
        let mut b = Builder::new(80, false, false);
        b.text_left = 9; // old + now + two spaces + cursor
        b.push(frame.row_graphemes(2), None);
        b.push(frame.row_graphemes(1), Some(5));
        b.push(frame.row_graphemes(0), None);
        assert_eq!(b.text_left, 0);
        assert!(!b.frame.clipped);
        assert!(b.frame.rows[0].is_empty());
        let line = &b.frame.rows[1];
        assert_eq!(line.len(), 2);
        assert_eq!(line[0].0, "now  ");
        assert_eq!(line[1].0, " ");
        assert_eq!(line[1].3, CURSOR);
        assert_eq!(b.frame.rows[2][0].0, "old");
    }

    #[test]
    fn reverse_video_composes_with_inverse_and_completed_cards_keep_paint() {
        let mut t = Terminal::new(2, 8).unwrap();
        t.feed(b"\x1b[?5hA\x1b[7mB\x1b[0;31;40mC\x1b[38;2;1;2;3;49mD\x1b[0m")
            .unwrap();
        let Reply::Frame { frame } = Reply::hosted(&t.frame().unwrap()) else {
            panic!()
        };
        assert_ne!(frame.rows[0][0].3 & INVERSE, 0);
        assert_eq!(frame.rows[0][1].3 & INVERSE, 0);
        let red = &frame.rows[0][2];
        assert_eq!((red.1, red.2, red.3), (7, 1, INVERSE));
        let rgb = &frame.rows[0][3];
        assert_eq!((rgb.1, rgb.2, rgb.3), (-1, 0x1010203, INVERSE));
        let rows = frame.into_card_rows();
        assert!(rows.iter().flatten().all(|r| r.3 & CURSOR == 0));
        assert_eq!(rows[1][0].0, "        ");
        assert_ne!(rows[1][0].3 & INVERSE, 0);

        t.feed(b"\x1b[?5l\x1b[2J\x1b[H\x1b[4m  \x1b[0m  ").unwrap();
        let Reply::Frame { frame } = Reply::hosted(&t.frame().unwrap()) else {
            panic!()
        };
        let rows = frame.into_card_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 1);
        assert_eq!(rows[0][0].0, "  ");
        assert_ne!(rows[0][0].3 & UNDERLINE, 0);
    }

    #[test]
    fn style_exhaustion_keeps_final_run_text_and_cursor_and_reports_clipping() {
        let mut t = Terminal::new(1, 10).unwrap();
        t.feed(b"\x1b[31mABC\x1b[32mDEF").unwrap();
        let frame = t.frame().unwrap();
        let mut b = Builder::new(10, false, false);
        b.runs_left = 1;
        b.push(frame.row_graphemes(0), Some(6));
        assert!(b.frame.clipped);
        let line = &b.frame.rows[0];
        assert_eq!(line.len(), 3);
        assert_eq!(line[0].0, "ABC");
        assert_ne!(line[0].1, -1);
        assert_eq!(line[1].0, "DEF");
        assert_eq!(line[1].1, -1);
        assert_eq!(line[2].3, CURSOR);
        let Reply::Frame { frame } = b.frame.finish("") else {
            panic!()
        };
        assert!(frame.valid());
    }

    #[test]
    fn native_wide_grapheme_must_fit_both_columns() {
        let mut grid = jterm_engine::TerminalGrid::new(1, MAX_COLS + 1);
        grid.get_mut(0, 0).character = 'A';
        let head = grid.get_mut(0, MAX_COLS - 1);
        head.character = '宽';
        head.flags.set_wide(true);
        grid.get_mut(0, MAX_COLS).flags.set_wide_continuation(true);
        let row = NativeRichRow::live(&grid, 0, grid.cols()).unwrap();
        let mut b = Builder::new(MAX_COLS, false, false);
        b.push(row.graphemes(), Some(MAX_COLS - 1));
        assert!(b.frame.clipped);
        assert_eq!(b.frame.rows[0].len(), 1);
        assert_eq!(b.frame.rows[0][0].0, "A");
    }
}
