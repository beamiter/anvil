//! Bounded parsing for visible artifact links in the terminal and Quick Select.
//! Parsing only validates spelling. Opening a file requires a separate local check.
use std::borrow::Cow;
use std::path::{Component, Path};

pub(crate) const PREFIX: &str = "sandbox:/mnt/data/";
pub(crate) const MAX_URI: usize = 4096;
pub(crate) const INVALID: &str = "无法预览：请使用 /mnt/data 下的本地文件链接。";

pub(crate) fn closing_bracket(c: char) -> Option<char> {
    Some(match c {
        '(' => ')',
        '（' => '）',
        '[' => ']',
        '【' => '】',
        '<' => '>',
        '《' => '》',
        '「' => '」',
        '『' => '』',
        '“' => '”',
        '‘' => '’',
        _ => return None,
    })
}

// Return the exact text and the unconsumed suffix for a copy-only scan.
// The generic tokenizer may already have skipped a leading '<' or '（'.
pub(crate) fn take(text: &str, prev: Option<char>) -> Option<(&str, &str)> {
    let first = text.chars().next()?;
    // Look no farther than the first label, even on a long line of '['.
    let markdown = text.strip_prefix('[').and_then(|label| {
        let end = label.find(['[', ']'])?;
        label[end..]
            .strip_prefix("](")
            .filter(|target| target.starts_with(PREFIX))
    });
    let (rest, left) = if let Some(target) = markdown {
        (target, Some('('))
    } else if wrapper_end(first).is_some() {
        (&text[first.len_utf8()..], Some(first))
    } else {
        (text, prev)
    };
    let uri = visible_uri(rest, left)?;
    let mut after = &rest[uri.len()..];
    if let Some(close) = left.and_then(wrapper_end) {
        after = after.trim_start_matches(' ').strip_prefix(close)?;
    }
    if after.starts_with([',', ';']) && after[1..].starts_with(PREFIX) {
        after = &after[1..];
    }
    Some((uri, after))
}

fn wrapper_end(c: char) -> Option<char> {
    match c {
        '"' | '\'' | '\u{0060}' => Some(c),
        _ => closing_bracket(c),
    }
}

// Parse from the known URI start, never from a hidden OSC target.
pub(crate) fn visible_uri(rest: &str, prev: Option<char>) -> Option<&str> {
    let path = rest.strip_prefix(PREFIX)?;
    // A visible wrapper permits spaces and punctuation in a filename.
    // Inside the URI, consume balanced brackets as part of the name.
    let wrapper = prev.and_then(wrapper_end);
    let mut nested = Vec::new();
    let mut end = path.len();
    for (i, c) in path.char_indices() {
        if PREFIX.len() + i > MAX_URI {
            return None;
        }
        if nested.last() == Some(&c) {
            nested.pop();
        } else if let Some(close) = closing_bracket(c) {
            nested.push(close);
        } else if Some(c) == wrapper
            || "）)]】>》」』”’↵│┃".contains(c)
            || matches!(c, '\t' | '\r' | '\n')
            || (wrapper.is_none()
                && nested.is_empty()
                // A comma in a filename is literal, except between two links.
                && (" |，；。！？、：\"'\u{0060}".contains(c)
                    || (matches!(c, ',' | ';') && path[i + 1..].starts_with(PREFIX))))
        {
            end = i;
            break;
        }
    }
    if !nested.is_empty() {
        return None;
    }
    let name = if wrapper.is_some() {
        &path[..end]
    } else {
        path[..end].trim_end_matches(|c: char| " .,;:!?，。；：！？、".contains(c))
    };
    let size = PREFIX.len() + name.len();
    if let Some(close) = wrapper {
        if !path[end..].starts_with(close) {
            return None;
        }
    }
    let uri = &rest[..size];
    artifact_path(uri).ok()?;
    Some(uri)
}

pub(crate) fn unsafe_character(c: char) -> bool {
    c == '�' || c.is_control() || jterm_core::review_input::is_terminal_visual_spoofing_character(c)
}

fn decode(raw: &str) -> Result<Cow<'_, str>, &'static str> {
    if !raw.contains('%') {
        return Ok(Cow::Borrowed(raw));
    }
    let mut bytes = Vec::with_capacity(raw.len());
    let mut input = raw.bytes();
    while let Some(b) = input.next() {
        if b == b'%' {
            let mut hex = || {
                input
                    .next()
                    .and_then(|c| (c as char).to_digit(16))
                    .ok_or(INVALID)
            };
            bytes.push((hex()? * 16 + hex()?) as u8);
        } else {
            bytes.push(b);
        }
    }
    String::from_utf8(bytes)
        .map(Cow::Owned)
        .map_err(|_| INVALID)
}

// Hover shares the same bounded, filesystem-free URI validation as open.
// Split the fragment before decoding so %23 remains a literal filename byte.
pub(crate) fn artifact_path(uri: &str) -> Result<Cow<'_, str>, &'static str> {
    if uri.len() > MAX_URI {
        return Err(INVALID);
    }
    let raw = uri.strip_prefix(PREFIX).ok_or(INVALID)?;
    let name = if let Some((name, fragment)) = raw.split_once('#') {
        if decode(fragment)?.chars().any(unsafe_character) {
            return Err(INVALID);
        }
        name
    } else {
        raw
    };
    if name.is_empty() || name.contains('?') {
        return Err(INVALID);
    }
    let value = decode(name)?;
    if value.chars().any(unsafe_character)
        || value.contains('\\')
        || Path::new(value.as_ref())
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(INVALID);
    }
    Ok(value)
}
