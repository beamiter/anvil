//! Quick Select works on a frozen, local snapshot. No query or candidate is
//! a command, an OSC 8 target, a path to resolve, or a request to a provider.
use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

pub(crate) const MAX_BYTES: usize = 128 * 1024;
const MAX_ITEMS: usize = 128;
const MAX_VALUE: usize = 2048;

pub(crate) struct Item {
    pub kind: &'static str,
    pub value: Arc<str>,
    search: String,
}

impl Item {
    pub fn hint(&self, position: usize) -> String {
        if position < 9 {
            format!("Alt+{}  ·  {}", position + 1, self.kind)
        } else {
            self.kind.to_owned()
        }
    }
}

/// One logical line. Counting bytes while reading the cells also bounds
/// memory when a wrapped row contains thousands of multi-scalar clusters.
pub(crate) struct GridLine {
    text: String,
    remaining: usize,
}

impl GridLine {
    pub fn push(&mut self, text: &str) -> Option<()> {
        let Some(left) = self.remaining.checked_sub(text.len()) else {
            self.remaining = 0;
            return None;
        };
        self.remaining = left;
        self.text.push_str(text);
        Some(())
    }
}

pub(crate) struct QuickSelect {
    items: Vec<Item>,
    seen: HashSet<Arc<str>>,
    visible: Vec<usize>,
    remaining: usize,
    limited: bool,
}

impl QuickSelect {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            seen: HashSet::new(),
            visible: Vec::new(),
            remaining: MAX_BYTES,
            limited: false,
        }
    }

    pub fn mark_limited(&mut self) {
        self.limited = true;
    }

    /// Visit complete logical lines, newest first. If part of a line is
    /// hidden or missing, discard the entire line, never a partial address.
    /// The grid and all later text sources share one byte budget.
    pub fn scan_grid(
        &mut self,
        rows: usize,
        wrapped: impl Fn(usize) -> bool,
        mut read: impl FnMut(usize, &mut GridLine) -> Option<()>,
    ) {
        let mut line = GridLine {
            text: String::new(),
            remaining: self.remaining,
        };
        let mut start = rows;
        while start > 0 {
            if line.remaining == 0 || self.items.len() == MAX_ITEMS {
                self.mark_limited();
                break;
            }
            let end = start;
            start -= 1;
            while start > 0 && wrapped(start - 1) {
                start -= 1;
            }
            line.text.clear();
            if wrapped(end - 1) || !(start..end).all(|row| read(row, &mut line).is_some()) {
                self.mark_limited();
                continue;
            }
            self.scan(&line.text);
        }
        self.remaining = line.remaining;
    }

    /// Sources are delivered most recent first. Never join separate commands,
    /// or offer a suffix of a value bisected by our snapshot budget.
    pub fn scan(&mut self, text: &str) {
        self.scan_archive(text, std::iter::empty());
    }

    /// The archive keeps styles in ascending UTF-8 byte order. Walk them
    /// backwards with the logical lines, in the original byte coordinates.
    /// Omitting an entire affected line also prevents matching either side of
    /// hidden text as a standalone path.
    pub fn scan_archive(
        &mut self,
        text: &str,
        hidden: impl DoubleEndedIterator<Item = std::ops::Range<usize>>,
    ) {
        let mut hidden = hidden.rev().peekable();
        let mut line_end = text.strip_suffix('\n').unwrap_or(text).len();
        if self.remaining == 0 || self.items.len() == MAX_ITEMS {
            self.limited |= !text.is_empty();
            return;
        }
        let start = text.len().saturating_sub(self.remaining);
        let text = if start == 0 {
            text
        } else {
            self.limited = true;
            let start = text.ceil_char_boundary(start);
            if text.as_bytes()[start - 1] == b'\n' {
                &text[start..]
            } else {
                text[start..].split_once('\n').map_or("", |(_, tail)| tail)
            }
        };
        self.remaining = if start == 0 {
            self.remaining - text.len()
        } else {
            0
        };
        for line in text.rsplit_terminator('\n') {
            let line_start = line_end - line.len();
            while hidden.next_if(|span| span.start >= line_end).is_some() {}
            line_end = line_start.saturating_sub(1);
            if hidden.peek().is_some_and(|span| span.end > line_start) {
                self.mark_limited();
                continue;
            }
            let mut rest = line.strip_suffix('\r').unwrap_or(line);
            while !rest.is_empty() {
                if self.items.len() == MAX_ITEMS {
                    self.limited = true;
                    return;
                }
                rest = rest.trim_start_matches(separator);
                let Some(first) = rest.chars().next() else {
                    break;
                };
                let value = if quote(first) {
                    // A quoted path may contain spaces. A missing closing
                    // quote cannot turn its leading fragment into a match.
                    let body = &rest[first.len_utf8()..];
                    let Some((token, after)) = body.split_once(first) else {
                        break;
                    };
                    rest = after;
                    token
                } else {
                    let (token, after) = rest.split_at(word_end(rest));
                    rest = after;
                    unquote(token)
                };
                if value.is_empty() || value.len() > MAX_VALUE {
                    self.limited |= value.len() > MAX_VALUE;
                    continue;
                }
                let Some(kind) = classify(value) else {
                    continue;
                };
                if value.chars().any(|ch| {
                    ch.is_control()
                        || ch == '\u{fffd}'
                        || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
                }) || self.seen.contains(value)
                {
                    continue;
                }
                let value: Arc<str> = value.into();
                self.seen.insert(value.clone());
                self.visible.push(self.items.len());
                self.items.push(Item {
                    kind,
                    search: format!("{kind} {value}").to_lowercase(),
                    value,
                });
            }
        }
    }

    /// Only the visible index changes when the user types. Pointer identity
    /// stays attached to the original item through filtering and navigation.
    pub fn filter(&mut self, query: &str) {
        self.visible.clear();
        let needle = query.trim().to_lowercase();
        self.visible.extend(
            self.items
                .iter()
                .enumerate()
                .filter_map(|(id, item)| item.search.contains(&needle).then_some(id)),
        );
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn results(&self) -> impl ExactSizeIterator<Item = (usize, &Item)> {
        self.visible.iter().map(|&id| (id, &self.items[id]))
    }

    pub fn status(&self) -> String {
        let scope = if self.limited {
            " · Limited snapshot"
        } else {
            ""
        };
        format!("{} of {}{scope}", self.len(), self.items.len())
    }

    /// A named row must still belong to the filter. Bulk copy is explicit,
    /// bounded by the snapshot budget, and never adds a trailing newline.
    pub fn copy_row(&self, id: usize) -> Option<String> {
        self.visible.binary_search(&id).ok()?;
        Some(self.items[id].value.to_string())
    }

    pub fn copy_at(&self, position: usize) -> Option<String> {
        self.copy_row(*self.visible.get(position)?)
    }

    pub fn copy_all(&self) -> Option<String> {
        (!self.visible.is_empty()).then(|| {
            self.results()
                .map(|(_, item)| item.value.as_ref())
                .collect::<Vec<_>>()
                .join("\n")
        })
    }
}

fn separator(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '<' | '>' | '|' | '，' | '。' | '；' | '、' | '：' | '（' | '）'
    )
}

fn quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '\x60')
}

/// Shell quoting is recognized at token boundaries. An apostrophe in
/// "can't open" or in a filename must not swallow the rest of the line.
fn word_end(text: &str) -> usize {
    let mut previous = '\0';
    let mut escaped = false;
    for (offset, ch) in text.char_indices() {
        let in_word = ch == '\'' && !matches!(previous, '=' | ':' | '(' | '[' | '{' | ',');
        if (separator(ch) && !(escaped && ch == ' ')) || (quote(ch) && !in_word) {
            return offset;
        }
        escaped = ch == '\\' && !escaped;
        previous = ch;
    }
    text.len()
}

/// Strip prose and shell punctuation only at the boundary. An internal
/// query, anchor, balanced URL parentheses or IPv6 brackets are data.
fn unquote(token: &str) -> &str {
    let mut value = token.trim_start_matches(['(', '{']);
    if let Some((_, target)) = value.split_once("](") {
        value = target;
    }
    if let Some((key, rhs)) = value.split_once('=') {
        if key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            value = rhs;
        }
    }
    value = value.trim_end_matches([',', ';', '}', '!']);
    if !value.ends_with("/..") && !value.ends_with("/.") {
        value = value.trim_end_matches('.');
    }
    if !value.ends_with("::") {
        value = value.strip_suffix(':').unwrap_or(value);
    }
    if value.ends_with(')') {
        let opens = value.matches('(').count();
        let closes = value.matches(')').count();
        let trim = closes
            .saturating_sub(opens)
            .min(value.len() - value.trim_end_matches(')').len());
        value = &value[..value.len() - trim];
    }
    if let Some(inner) = value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        return inner;
    }
    value
}

fn classify(value: &str) -> Option<&'static str> {
    if let Some((scheme, rest)) = value.split_once("://") {
        return (!rest.is_empty()
            && !value.contains(' ')
            && (!rest.starts_with('/') || scheme.eq_ignore_ascii_case("file"))
            && [
                "https", "http", "ws", "wss", "ssh", "git", "git+ssh", "ftp", "sftp", "file",
            ]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s)))
        .then_some("URL");
    }
    if matches!(value.len(), 7..=40 | 64)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && (value.len() >= 40 || value.bytes().any(|b| b.is_ascii_alphabetic()))
    {
        return Some("Hash");
    }
    if value.len() == 36 && uuid::Uuid::try_parse(value).is_ok() {
        return Some("UUID");
    }
    if (value.contains('.') || value.contains(':'))
        && (value.parse::<IpAddr>().is_ok()
            || value.parse::<SocketAddr>().is_ok()
            || value
                .strip_prefix("localhost:")
                .is_some_and(|p| p.parse::<u16>().is_ok()))
    {
        return Some("Address");
    }
    let base = value
        .rsplit_once(':')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()));
    if base.is_some_and(|(path, _)| path.parse::<IpAddr>().is_ok()) {
        // An invalid port on an IP cannot be a source file line number.
        return None;
    }
    if base.is_some_and(|(path, _)| path.contains('.') && !path.starts_with(':'))
        || value.split_once('/').is_some_and(|(dir, name)| {
            !name.is_empty()
                && !dir.contains(['=', ':'])
                && !value.bytes().all(|b| b.is_ascii_digit() || b == b'/')
        })
        || (value.as_bytes().get(1..3) == Some(b":\\") && value.as_bytes()[0].is_ascii_alphabetic())
    {
        return Some("Path");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concealment_offsets_survive_utf8_newlines_and_a_bounded_tail() {
        for suffix in ["", "\n", "\r\n"] {
            let text = format!("./old\n./中文\n./secret-one\r\n./secret-two\n\n./new{suffix}");
            let a = text.find("one").unwrap();
            let b = text.find("two").unwrap();
            let mut picker = QuickSelect::new();
            picker.remaining = text.len() - 3;
            picker.scan_archive(&text, std::iter::once(a..b + 3));
            assert_eq!(picker.copy_all().as_deref(), Some("./new\n./中文"));
            assert_eq!(picker.remaining, 0);
            let mut picker = QuickSelect::new();
            picker.scan_archive(&text, [a..a + 3, b..b + 3].into_iter());
            assert_eq!(picker.copy_all().as_deref(), Some("./new\n./中文\n./old"));
        }
    }

    #[test]
    fn refuses_clipped_and_hidden_logical_lines_and_shares_the_budget() {
        let mut picker = QuickSelect::new();
        let data = [
            "./ok",
            "https://",
            "hidden/",
            "./next",
            "https://incomplete",
        ];
        picker.scan_grid(
            data.len(),
            |row| matches!(row, 1 | 4),
            |row, line| {
                (row != 2).then_some(())?;
                line.push(data[row])
            },
        );
        assert_eq!(picker.copy_all().as_deref(), Some("./next\n./ok"));
        assert!(picker.limited);
        let mut picker = QuickSelect::new();
        let text = "a".repeat(MAX_BYTES - 1);
        picker.scan_grid(
            2,
            |row| row == 0,
            |row, line| line.push(if row == 0 { &text } else { "汉" }),
        );
        picker.scan("./out-of-budget");
        assert!(picker.limited);
        assert!(picker.copy_all().is_none());
    }

    #[test]
    fn exact_values_newest_line_first_and_duplicates_keep_their_latest_spelling() {
        let mut picker = QuickSelect::new();
        picker.scan("a2bc124 ./old https://host/x\n  --> src/中文.rs:9:4: (https://host/a_(b)?x=1&y=2#f).\r\nhttps://host/x a2bc124");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://host/x\na2bc124\nsrc/中文.rs:9:4\nhttps://host/a_(b)?x=1&y=2#f\n./old")
        );
        picker.filter("PATH");
        assert_eq!(picker.copy_at(0).as_deref(), Some("src/中文.rs:9:4"));
        assert_eq!(picker.copy_row(0), None);
        picker.filter("中文");
        assert_eq!(picker.copy_all().as_deref(), Some("src/中文.rs:9:4"));
        picker.filter("?");
        assert_eq!(picker.len(), 1);
        picker.filter("no hits");
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.copy_at(0), None);
        picker.filter("");
        assert_eq!(picker.len(), 5);
    }

    #[test]
    fn addresses_diagnostics_and_quoted_paths_are_atomic() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"IP=127.0.0.1:8080 [2001:db8::1]:443 localhost:3000 "/tmp/a b.rs" "C:\Users\me\a.rs" tests.rs:12 550e8400-e29b-41d4-a716-446655440000 20261212 1/2"#);
        assert_eq!(picker.copy_all().as_deref(), Some(
            "127.0.0.1:8080\n[2001:db8::1]:443\nlocalhost:3000\n/tmp/a b.rs\nC:\\Users\\me\\a.rs\ntests.rs:12\n550e8400-e29b-41d4-a716-446655440000"));
    }

    #[test]
    fn prose_shell_and_markdown_delimiters_preserve_the_payload() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"can't open ./O'Brien.rs:10:2. [docs](https://x/a_(b)#z) FILE='/tmp/b c' /tmp/some\ file /tmp/.. 192.0.2.1:65536 wss://example.test/chat https:///broken"#);
        assert_eq!(picker.copy_all().as_deref(), Some(
            "./O'Brien.rs:10:2\nhttps://x/a_(b)#z\n/tmp/b c\n/tmp/some\\ file\n/tmp/..\nwss://example.test/chat"));
    }

    #[test]
    fn exact_boundary_is_inclusive_and_unterminated_quotes_do_not_leak_a_prefix() {
        let mut picker = QuickSelect::new();
        let exact = format!("/{}", "x".repeat(MAX_VALUE - 1));
        picker.scan(&format!("{exact} '/tmp/missing end"));
        assert_eq!(picker.copy_at(0).as_deref(), Some(exact.as_str()));
        assert_eq!(picker.len(), 1);
        let mut picker = QuickSelect::new();
        picker.scan(&format!("ignored\n/ok\n{}", " ".repeat(MAX_BYTES - 4)));
        assert_eq!(picker.copy_all().as_deref(), Some("/ok"));
        assert!(picker.status().contains("Limited"));
    }

    #[test]
    fn hidden_or_oversized_values_never_become_copyable_prefixes() {
        let mut picker = QuickSelect::new();
        picker.scan(&format!("https://example.test/{} /tmp/a\u{202e}b /tmp/c\u{200b}d /tmp/e\u{fff9}f /tmp/g\u{fffd}h /bad\0path /tmp/ok", "a".repeat(MAX_VALUE)));
        assert_eq!(picker.copy_all().as_deref(), Some("/tmp/ok"));
        assert!(picker.status().contains("Limited"));
        let mut picker = QuickSelect::new();
        picker.scan(&format!(
            "https://x/{}a/b\n/tmp/end",
            "界".repeat(MAX_BYTES)
        ));
        picker.scan("https://earlier");
        assert_eq!(picker.copy_all().as_deref(), Some("/tmp/end"));
    }

    #[test]
    fn cap_and_filter_do_not_reorder_or_retarget_a_row() {
        let mut picker = QuickSelect::new();
        picker.scan(
            &(0..500)
                .map(|id| format!("/path/{id}\n"))
                .collect::<String>(),
        );
        assert_eq!(picker.len(), MAX_ITEMS);
        assert_eq!(picker.copy_at(0).as_deref(), Some("/path/499"));
        picker.filter("path/48");
        assert_eq!(picker.copy_row(0), None);
        assert_eq!(picker.copy_row(10).as_deref(), Some("/path/489"));
        assert_eq!(picker.results().next().unwrap().1.hint(0), "Alt+1  ·  Path");
        picker.mark_limited();
        assert_eq!(picker.status(), "10 of 128 · Limited snapshot");
    }
}
