//! Offline SGR replay used by the terminal grid regression tests.

use crate::block_view::ansi256_to_rgb;
use relm4::gtk::gdk::RGBA;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Default, PartialEq)]
pub struct AnsiStyleState {
    pub foreground: Option<RGBA>,
    pub background: Option<RGBA>,
    pub bold: bool,
    pub italic: bool,
    pub underline_style: UnderlineStyle,
    pub underline_color: Option<RGBA>,
    pub strikethrough: bool,
    pub dim: bool,
    pub reverse: bool,
    pub hidden: bool,
    pub overline: bool,
    pub blink: bool,
    pub hyperlink: Option<String>,
}

#[derive(Clone)]
pub struct AnsiTextRun {
    pub text: String,
    pub style: AnsiStyleState,
}

fn rgb(r: u8, g: u8, b: u8) -> RGBA {
    RGBA::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0)
}

/// Iterator over `;`-separated SGR parameter chunks, with a leading private
/// marker (`?`, `>`, `=`) stripped. Borrows from the input bytes so callers
/// don't pay an allocation per CSI.
pub(crate) struct SgrChunks<'a> {
    rest: &'a [u8],
    done: bool,
}

impl<'a> SgrChunks<'a> {
    pub(crate) fn new(mut params: &'a [u8]) -> Self {
        if matches!(params.first(), Some(&b'?') | Some(&b'>') | Some(&b'=')) {
            params = &params[1..];
        }
        SgrChunks {
            rest: params,
            done: false,
        }
    }
}

impl<'a> Iterator for SgrChunks<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        if self.done {
            return None;
        }
        match memchr::memchr(b';', self.rest) {
            Some(i) => {
                let (head, tail) = self.rest.split_at(i);
                self.rest = &tail[1..];
                Some(head)
            }
            None => {
                self.done = true;
                Some(self.rest)
            }
        }
    }
}

#[inline]
pub(crate) fn bytes_to_u32(bytes: &[u8]) -> u32 {
    let mut acc: u32 = 0;
    for &b in bytes {
        if b.is_ascii_digit() {
            acc = acc.saturating_mul(10).saturating_add((b - b'0') as u32);
        } else {
            return acc;
        }
    }
    acc
}

#[inline]
fn bytes_to_u8(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() {
        return None;
    }
    let v = bytes_to_u32(bytes);
    if v <= 255 {
        Some(v as u8)
    } else {
        None
    }
}

fn parse_colon_color_bytes<'a>(
    mut sub_parts: impl Iterator<Item = &'a [u8]>,
    palette: &[RGBA; 16],
) -> Option<RGBA> {
    let mode = bytes_to_u32(sub_parts.next()?);
    match mode {
        5 => {
            let idx = sub_parts.find_map(bytes_to_u8)?;
            let (r, g, b) = ansi256_to_rgb(idx, palette);
            Some(rgb(r, g, b))
        }
        2 => {
            let mut last = [0u8; 3];
            let mut count = 0usize;
            for n in sub_parts.filter_map(bytes_to_u8) {
                last[count % 3] = n;
                count += 1;
            }
            if count >= 3 {
                let start = count % 3;
                Some(rgb(
                    last[start],
                    last[(start + 1) % 3],
                    last[(start + 2) % 3],
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_colon_sgr(style: &mut AnsiStyleState, part: &[u8], palette: &[RGBA; 16]) {
    let mut sub_parts = part.split(|&b| b == b':');
    let base = bytes_to_u32(sub_parts.next().unwrap_or_default());
    match base {
        4 => {
            let sub = sub_parts.next().map(bytes_to_u32).unwrap_or(1);
            style.underline_style = match sub {
                0 => UnderlineStyle::None,
                1 => UnderlineStyle::Single,
                2 => UnderlineStyle::Double,
                3 => UnderlineStyle::Curly,
                4 => UnderlineStyle::Dotted,
                5 => UnderlineStyle::Dashed,
                _ => UnderlineStyle::Single,
            };
        }
        38 | 48 | 58 => {
            if let Some(color) = parse_colon_color_bytes(sub_parts, palette) {
                match base {
                    38 => style.foreground = Some(color),
                    48 => style.background = Some(color),
                    _ => style.underline_color = Some(color),
                }
            }
        }
        _ => {}
    }
}

fn parse_extended_color<'a>(chunks: &mut SgrChunks<'a>, palette: &[RGBA; 16]) -> Option<RGBA> {
    match chunks.next()? {
        b"5" => {
            let ci = bytes_to_u8(chunks.next()?)?;
            let (r, g, b) = ansi256_to_rgb(ci, palette);
            Some(rgb(r, g, b))
        }
        b"2" => {
            let r = bytes_to_u8(chunks.next()?)?;
            let g = bytes_to_u8(chunks.next()?)?;
            let b = bytes_to_u8(chunks.next()?)?;
            Some(rgb(r, g, b))
        }
        _ => None,
    }
}

/// Parse SGR params from raw param bytes (semicolon-separated, with optional
/// colon-delimited sub-parameters). Avoids the per-CSI `Vec<String>` and
/// `String::parse::<u32>` round-trip the old `&[String]` signature forced.
pub fn parse_sgr_params(style: &mut AnsiStyleState, params: &[u8], palette: &[RGBA; 16]) {
    // Empty params == bare `\e[m` == reset.
    let mut chunks = SgrChunks::new(params);
    while let Some(part) = chunks.next() {
        if part.contains(&b':') {
            parse_colon_sgr(style, part, palette);
            continue;
        }

        let param = if part.is_empty() {
            0
        } else {
            bytes_to_u32(part)
        };

        match param {
            0 => {
                let link = style.hyperlink.take();
                *style = AnsiStyleState::default();
                style.hyperlink = link;
            }
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline_style = UnderlineStyle::Single,
            5 | 6 => style.blink = true,
            9 => style.strikethrough = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            25 => style.blink = false,
            24 => {
                style.underline_style = UnderlineStyle::None;
                style.underline_color = None;
            }
            29 => style.strikethrough = false,
            30..=37 => {
                let (r, g, b) = ansi256_to_rgb((param - 30) as u8, palette);
                style.foreground = Some(rgb(r, g, b));
            }
            39 => style.foreground = None,
            40..=47 => {
                let (r, g, b) = ansi256_to_rgb((param - 40) as u8, palette);
                style.background = Some(rgb(r, g, b));
            }
            49 => style.background = None,
            90..=97 => {
                let (r, g, b) = ansi256_to_rgb((param - 90 + 8) as u8, palette);
                style.foreground = Some(rgb(r, g, b));
            }
            100..=107 => {
                let (r, g, b) = ansi256_to_rgb((param - 100 + 8) as u8, palette);
                style.background = Some(rgb(r, g, b));
            }
            38 | 48 => {
                if let Some(color) = parse_extended_color(&mut chunks, palette) {
                    if param == 38 {
                        style.foreground = Some(color);
                    } else {
                        style.background = Some(color);
                    }
                }
            }
            58 => {
                if let Some(color) = parse_extended_color(&mut chunks, palette) {
                    style.underline_color = Some(color);
                }
            }
            59 => style.underline_color = None,
            7 => style.reverse = true,
            8 => style.hidden = true,
            27 => style.reverse = false,
            28 => style.hidden = false,
            53 => style.overline = true,
            55 => style.overline = false,
            _ => {}
        }
    }
}

fn set_cell(line: &mut Vec<(char, AnsiStyleState)>, col: usize, c: char, style: &AnsiStyleState) {
    if col < line.len() {
        line[col] = (c, style.clone());
    } else {
        while line.len() < col {
            line.push((' ', AnsiStyleState::default()));
        }
        line.push((c, style.clone()));
    }
}

fn flush_line(runs: &mut Vec<AnsiTextRun>, line: &mut Vec<(char, AnsiStyleState)>) {
    if !line.is_empty() {
        let mut cur_style = line[0].1.clone();
        let mut cur_text = String::new();
        for (c, st) in line.iter() {
            if *st != cur_style {
                if !cur_text.is_empty() {
                    runs.push(AnsiTextRun {
                        text: std::mem::take(&mut cur_text),
                        style: cur_style.clone(),
                    });
                }
                cur_style = st.clone();
            }
            cur_text.push(*c);
        }
        if !cur_text.is_empty() {
            runs.push(AnsiTextRun {
                text: cur_text,
                style: cur_style,
            });
        }
        line.clear();
    }
}

/// Parse ANSI text into styled runs. The concatenation of `run.text` is the
/// plain text.
pub fn ansi_text_runs(input: &str, palette: &[RGBA; 16]) -> Vec<AnsiTextRun> {
    let mut runs: Vec<AnsiTextRun> = Vec::new();
    let mut style = AnsiStyleState::default();
    let mut line: Vec<(char, AnsiStyleState)> = Vec::new();
    let mut col = 0usize;
    let mut i = 0usize;
    let bytes = input.as_bytes();

    while i < input.len() {
        let c = input[i..].chars().next().unwrap();
        let next_i = i + c.len_utf8();
        match c {
            '\x1b' => {
                i = next_i;
                if i >= input.len() {
                    break;
                }
                let esc = input[i..].chars().next().unwrap();
                i += esc.len_utf8();
                match esc {
                    '[' => {
                        let start = i;
                        while i < input.len() {
                            let ch = input[i..].chars().next().unwrap();
                            if ('@'..='~').contains(&ch) {
                                break;
                            }
                            i += ch.len_utf8();
                        }
                        if i < input.len() {
                            let final_c = input[i..].chars().next().unwrap();
                            let params = &bytes[start..i];
                            i += final_c.len_utf8();
                            match final_c {
                                'm' => {
                                    if params.is_empty() {
                                        parse_sgr_params(&mut style, b"0", palette);
                                    } else {
                                        parse_sgr_params(&mut style, params, palette);
                                    }
                                }
                                'K' => {
                                    let n = bytes_to_u32(params);
                                    match n {
                                        0 => line.truncate(col),
                                        2 => line.clear(),
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    ']' => {
                        let payload_start = i;
                        let mut payload_end = i;
                        while i < input.len() {
                            let ch = input[i..].chars().next().unwrap();
                            if ch == '\x07' {
                                payload_end = i;
                                i += ch.len_utf8();
                                break;
                            }
                            if ch == '\x1b' {
                                let after_esc = i + ch.len_utf8();
                                if after_esc < input.len() {
                                    let next = input[after_esc..].chars().next().unwrap();
                                    if next == '\\' {
                                        payload_end = i;
                                        i = after_esc + next.len_utf8();
                                        break;
                                    }
                                }
                            }
                            i += ch.len_utf8();
                            payload_end = i;
                        }
                        if payload_end >= payload_start {
                            let payload = &input[payload_start..payload_end];
                            if let Some(rest) = payload.strip_prefix("8;") {
                                if let Some(semi) = rest.find(';') {
                                    let uri = &rest[semi + 1..];
                                    style.hyperlink = if uri.is_empty() {
                                        None
                                    } else {
                                        Some(uri.to_string())
                                    };
                                }
                            }
                        }
                    }
                    '(' | ')' if i < input.len() => {
                        let ch = input[i..].chars().next().unwrap();
                        i += ch.len_utf8();
                    }
                    _ => {}
                }
            }
            '\n' => {
                flush_line(&mut runs, &mut line);
                runs.push(AnsiTextRun {
                    text: "\n".to_string(),
                    style: AnsiStyleState::default(),
                });
                col = 0;
                i = next_i;
            }
            '\r' => {
                col = 0;
                i = next_i;
            }
            '\t' => {
                let next = ((col / 8) + 1) * 8;
                while col < next {
                    set_cell(&mut line, col, ' ', &style);
                    col += 1;
                }
                i = next_i;
            }
            '\x08' => {
                col = col.saturating_sub(1);
                i = next_i;
            }
            c if (c as u32) < 0x20 => i = next_i,
            c => {
                set_cell(&mut line, col, c, &style);
                col += 1;
                i = next_i;
            }
        }
    }
    flush_line(&mut runs, &mut line);
    runs
}

/// Encode an `AnsiStyleState` back into a CSI SGR sequence such that feeding
/// the result through `ansi_text_runs` reproduces the same style. Used by
/// `grid.rs` to keep colors and attributes alive across the offline cursor-
/// positioning replay — without this, colorized pager output (`less` with
/// `LESS=R`, `git log --color`, `top`) loses all its color when the recorded
/// block is rendered. Always begins with `0` (reset) so it's standalone.
pub fn encode_sgr(style: &AnsiStyleState) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(32);
    s.push_str("\x1b[0");
    if style.bold {
        s.push_str(";1");
    }
    if style.dim {
        s.push_str(";2");
    }
    if style.italic {
        s.push_str(";3");
    }
    match style.underline_style {
        UnderlineStyle::None => {}
        UnderlineStyle::Single => s.push_str(";4"),
        UnderlineStyle::Double => s.push_str(";21"),
        UnderlineStyle::Curly => s.push_str(";4:3"),
        UnderlineStyle::Dotted => s.push_str(";4:4"),
        UnderlineStyle::Dashed => s.push_str(";4:5"),
    }
    if style.blink {
        s.push_str(";5");
    }
    if style.reverse {
        s.push_str(";7");
    }
    if style.hidden {
        s.push_str(";8");
    }
    if style.strikethrough {
        s.push_str(";9");
    }
    if style.overline {
        s.push_str(";53");
    }
    let push_rgb = |s: &mut String, lead: &str, c: &RGBA| {
        let _ = write!(
            s,
            ";{lead};2;{};{};{}",
            (c.red() * 255.0) as u8,
            (c.green() * 255.0) as u8,
            (c.blue() * 255.0) as u8,
        );
    };
    if let Some(c) = style.foreground.as_ref() {
        push_rgb(&mut s, "38", c);
    }
    if let Some(c) = style.background.as_ref() {
        push_rgb(&mut s, "48", c);
    }
    if let Some(c) = style.underline_color.as_ref() {
        push_rgb(&mut s, "58", c);
    }
    // hyperlink is OSC 8, not SGR; encoded separately if needed.
    s.push('m');
    s
}

mod tests {
    use super::*;

    fn palette() -> [RGBA; 16] {
        [
            rgb(0, 0, 0),
            rgb(128, 0, 0),
            rgb(0, 128, 0),
            rgb(128, 128, 0),
            rgb(0, 0, 128),
            rgb(128, 0, 128),
            rgb(0, 128, 128),
            rgb(192, 192, 192),
            rgb(128, 128, 128),
            rgb(255, 0, 0),
            rgb(0, 255, 0),
            rgb(255, 255, 0),
            rgb(0, 0, 255),
            rgb(255, 0, 255),
            rgb(0, 255, 255),
            rgb(255, 255, 255),
        ]
    }

    fn plain_text(runs: &[AnsiTextRun]) -> String {
        runs.iter().map(|run| run.text.as_str()).collect()
    }

    fn rgba_tuple(color: &RGBA) -> (u8, u8, u8) {
        (
            (color.red() * 255.0) as u8,
            (color.green() * 255.0) as u8,
            (color.blue() * 255.0) as u8,
        )
    }

    #[test]
    fn ansi256_color_cube_matches_xterm_levels() {
        let palette = palette();
        for (red, r) in [0, 95, 135, 175, 215, 255].into_iter().enumerate() {
            for (green, g) in [0, 95, 135, 175, 215, 255].into_iter().enumerate() {
                for (blue, b) in [0, 95, 135, 175, 215, 255].into_iter().enumerate() {
                    let idx = (16 + red * 36 + green * 6 + blue) as u8;
                    assert_eq!(ansi256_to_rgb(idx, &palette), (r, g, b), "index {idx}");
                }
            }
        }
    }

    #[test]
    fn ansi256_palette_and_grayscale_boundaries_are_preserved() {
        let palette = palette();
        for idx in 0..16 {
            assert_eq!(
                ansi256_to_rgb(idx, &palette),
                rgba_tuple(&palette[idx as usize])
            );
        }
        for idx in 232..=255 {
            let gray = 8 + (idx - 232) * 10;
            assert_eq!(ansi256_to_rgb(idx, &palette), (gray, gray, gray));
        }
    }

    #[test]
    fn ansi_text_runs_preserves_basic_sgr_styles() {
        let runs = ansi_text_runs("plain \x1b[31;1mred\x1b[0m done", &palette());
        assert_eq!(plain_text(&runs), "plain red done");

        let red = runs.iter().find(|run| run.text == "red").unwrap();
        assert!(red.style.bold);
        assert!(red.style.foreground.is_some());
    }

    #[test]
    fn ansi_text_runs_preserves_semicolon_truecolor() {
        let runs = ansi_text_runs("\x1b[38;2;12;34;56mfg", &palette());
        let fg = runs.iter().find(|run| run.text == "fg").unwrap();
        assert_eq!(
            fg.style.foreground.as_ref().map(rgba_tuple),
            Some((12, 34, 56))
        );
    }

    #[test]
    fn ansi_text_runs_preserves_colon_underline_style_and_color() {
        let runs = ansi_text_runs("\x1b[4:3;58:2::9:8:7mul", &palette());
        let ul = runs.iter().find(|run| run.text == "ul").unwrap();
        assert_eq!(ul.style.underline_style, UnderlineStyle::Curly);
        assert_eq!(
            ul.style.underline_color.as_ref().map(rgba_tuple),
            Some((9, 8, 7))
        );
    }

    #[test]
    fn ansi_text_runs_handles_osc8_links() {
        let runs = ansi_text_runs(
            "\x1b]8;;https://example.com\x07link\x1b]8;;\x07 tail",
            &palette(),
        );
        assert_eq!(plain_text(&runs), "link tail");

        let link = runs.iter().find(|run| run.text == "link").unwrap();
        assert_eq!(link.style.hyperlink.as_deref(), Some("https://example.com"));
        let tail = runs.iter().find(|run| run.text == " tail").unwrap();
        assert_eq!(tail.style.hyperlink, None);
    }

    #[test]
    fn ansi_text_runs_handles_carriage_return_and_wide_chars() {
        let runs = ansi_text_runs("hello\r你界", &palette());
        assert_eq!(plain_text(&runs), "你界llo");
    }
}
