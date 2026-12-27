// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! Only send the actual grid and bounded physical history. Never serialize
//! PTY output, OSC metadata, hyperlinks, the clipboard or concealed cells.
use super::wire::{
    unsafe_character, Frame, Input, Key, Reply, Run, HISTORY, MAX_COLS, MAX_ROWS, MAX_RUNS,
    MAX_TEXT,
};
use jterm_engine::{
    frame::{CellFrame, CellGrapheme, Screen},
    input::{encode_kitty_named_press, legacy_function_key_sequence, Modifiers},
    native_rich_text::NativeRichRow,
    native_terminal::NativeTerminal,
    retained_history::RetainedHistory,
    terminal::Terminal,
    Color, ScrollbackLine, UnderlineStyle,
};
use std::hash::{DefaultHasher, Hash, Hasher};

const CURSOR: u8 = 16;

fn color(c: Color) -> i32 {
    if let Color::Rgb(r, g, b) = c {
        i32::from_be_bytes([1, r, g, b])
    } else {
        c.palette_index().map_or(-1, i32::from)
    }
}

struct Builder {
    frame: Frame,
    text_left: usize,
    runs_left: usize,
}

impl Builder {
    fn new(cols: usize, alternate: bool) -> Self {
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
            },
            text_left: MAX_TEXT,
            runs_left: MAX_RUNS,
        }
    }

    // Work from the live bottom upwards. A large history or very decorated
    // older row cannot displace the most recent prompt. Drop decoration before
    // truncating text and keep the cursor at the physical grapheme head.
    fn push<'a>(&mut self, cells: impl Iterator<Item = CellGrapheme<'a>>, cursor: Option<usize>) {
        let mut line: Vec<Run> = Vec::new();
        for glyph in cells.take(MAX_COLS) {
            if glyph.column >= MAX_COLS {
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
            let Some(left) = self.text_left.checked_sub(text.len()) else {
                self.frame.clipped = true;
                break;
            };
            self.text_left = left;
            let block = cursor
                .is_some_and(|c| (glyph.column..glyph.column + glyph.cells.len()).contains(&c));
            let (fg, bg, mut style) = if self.runs_left == 0 || concealed {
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
            if block {
                style |= CURSOR;
            }
            if line
                .last()
                .is_none_or(|r| (r.1, r.2, r.3) != (fg, bg, style))
            {
                line.push(Run(String::new(), fg, bg, style));
                self.runs_left = self.runs_left.saturating_sub(1);
            }
            let out = &mut line.last_mut().unwrap().0;
            for c in text.chars() {
                out.push(if unsafe_character(c) { ' ' } else { c });
            }
        }
        while let Some(Run(text, _, -1, bits)) = line.last_mut() {
            if *bits & (CURSOR | 4 | 8) != 0 {
                break;
            }
            text.truncate(text.trim_end_matches(' ').len());
            if !text.is_empty() {
                break;
            }
            line.pop();
        }
        self.frame.rows.push(line);
    }

    fn result(mut self) -> Reply {
        self.frame.rows.reverse();
        Reply::Frame { frame: self.frame }
    }
}

impl Frame {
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
        let mut b = Builder::new(frame.cols(), frame.stamp().screen == Screen::Alternate);
        let cursor = frame.cursor();
        b.frame.clipped |= frame.rows().len() > MAX_ROWS;
        for row in (0..frame.rows().len()).rev().take(MAX_ROWS) {
            b.push(
                frame.row_graphemes(row),
                (cursor.visible && row == cursor.row).then_some(cursor.col),
            );
        }
        if let Some(t) = terminal.filter(|_| !b.frame.alternate) {
            let count = t
                .history_rows()
                .min(HISTORY)
                .min(MAX_ROWS - b.frame.rows.len());
            if let Ok(page) = t.history_page(0, count) {
                for row in (0..count).rev() {
                    b.push(page.row_graphemes(row), None);
                    b.frame.history += 1;
                }
            }
        }
        b.result()
    }

    #[allow(dead_code)] // Ember and Frost own a native grid.
    pub(crate) fn native(vt: &NativeTerminal, history: &RetainedHistory<ScrollbackLine>) -> Self {
        let screen = &vt.screen;
        let grid = &screen.grid;
        let mut b = Builder::new(grid.cols(), screen.use_alt_buffer);
        b.frame.clipped |= grid.rows() > MAX_ROWS;
        for row in (0..grid.rows()).rev().take(MAX_ROWS) {
            let Ok(live) = NativeRichRow::live(grid, row, grid.cols()) else {
                return Self::Busy;
            };
            let cursor = (row == screen.cursor_row && vt.protocol.modes().contains(&25))
                .then_some(screen.cursor_col);
            b.push(live.graphemes(), cursor);
        }
        if !screen.use_alt_buffer {
            for line in history
                .iter()
                .rev()
                .take(HISTORY.min(MAX_ROWS - b.frame.rows.len()))
            {
                let Ok(retained) = NativeRichRow::retained(line, MAX_COLS) else {
                    b.frame.clipped = true;
                    break;
                };
                b.push(retained.graphemes(), None);
                b.frame.history += 1;
            }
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
    /// A single queue admission includes the optional explicit submit.
    /// No user-supplied escape or control byte can reach this encoder.
    pub(crate) fn encode(
        &self,
        mut key: impl FnMut(&str, bool, bool) -> Option<Vec<u8>>,
    ) -> Option<Vec<u8>> {
        if !self.valid() {
            return None;
        }
        match self {
            Self::Text { text, submit } => {
                let mut out = text.as_bytes().to_vec();
                if *submit {
                    out.extend(key("Enter", false, false)?);
                }
                (out.len() <= jterm_engine::terminal::MAX_INPUT_BYTES).then_some(out)
            }
            Self::Key { key: k } => {
                let (name, shift, ctrl) = k.event();
                key(name, shift, ctrl)
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn native_bytes(
        &self,
        application: bool,
        backarrow: bool,
        flags: u16,
    ) -> Option<Vec<u8>> {
        self.encode(|name, shift, ctrl| {
            let key = Terminal::key_from_name(name).ok()?;
            let modifiers = Modifiers {
                shift,
                ctrl,
                ..Default::default()
            };
            if let Some(bytes) = encode_kitty_named_press(key, modifiers, flags) {
                return Some(bytes);
            }
            if let Some(seq) = legacy_function_key_sequence(key, modifiers, application) {
                return Some(seq.as_bytes().to_vec());
            }
            Some(match name {
                "Backspace" if backarrow => vec![8],
                "Backspace" => vec![127],
                "Escape" => vec![27],
                "Enter" => vec![13],
                "Tab" if shift => vec![27, b'[', b'Z'],
                "Tab" => vec![9],
                _ if ctrl => vec![name.as_bytes()[0] & 31],
                _ => return None,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::wire::MAX_INPUT_TEXT;
    use super::*;
    #[test]
    fn native_named_keys_and_submission() {
        let key = |key| Input::Key { key };
        assert_eq!(
            key(Key::Up).native_bytes(true, false, 0).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            key(Key::Up).native_bytes(false, false, 0).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(key(Key::CtrlC).native_bytes(true, false, 0).unwrap(), [3]);
        assert_eq!(
            key(Key::BackTab).native_bytes(false, false, 0).unwrap(),
            b"\x1b[Z"
        );
        let text = Input::Text {
            text: "中文".into(),
            submit: true,
        };
        assert_eq!(
            text.native_bytes(true, false, 0).unwrap(),
            "中文\r".as_bytes()
        );
        let boundary = Input::Text {
            text: "a".repeat(MAX_INPUT_TEXT),
            submit: true,
        };
        for flags in 0..=31 {
            let bytes = boundary.native_bytes(false, false, flags).unwrap();
            assert!(bytes.len() > MAX_INPUT_TEXT);
            assert!(bytes.len() <= jterm_engine::terminal::MAX_INPUT_BYTES);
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
}
