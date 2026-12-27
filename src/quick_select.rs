//! Quick Select works on a frozen, local snapshot. No query or candidate is
//! a command, an OSC 8 target, a path to resolve, or a request to a provider.
use std::{
    cell::OnceCell,
    collections::HashSet,
    net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6},
    sync::Arc,
};

pub(crate) const MAX_BYTES: usize = 128 * 1024;
pub(crate) const MAX_FILTER_CHARS: usize = 2048;
const MAX_ITEMS: usize = 128;
const MAX_VALUE: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Grid = 1,
    History = 2,
}

pub(crate) struct Item {
    pub kind: &'static str,
    pub value: Arc<str>,
    search: String,
    origin: Origin,
    // Path filtering and copying share one parse per frozen item.
    file: OnceCell<FileParts>,
    local: OnceCell<Option<LocalPath>>,
    location: OnceCell<Option<String>>,
    endpoint: OnceCell<Endpoint>,
}

// Only the ASCII coordinate suffix has the same length in both spellings.
// The parent offset belongs to the original value, never the folded key.
struct LocalPath {
    suffix: usize,
    parent_end: Option<usize>,
}

impl Item {
    fn search_value(&self) -> &str {
        // The search key starts with the ASCII category and a space.
        &self.search[self.kind.len() + 1..]
    }

    fn file_parts(&self) -> &FileParts {
        self.file
            .get_or_init(|| file_parts(self.kind, self.search_value()))
    }

    fn endpoint(&self) -> &Endpoint {
        self.endpoint
            .get_or_init(|| endpoint(self.kind, self.search_value()).unwrap_or_default())
    }

    fn host(&self) -> Option<&str> {
        let range = self.endpoint().host.clone();
        (!range.is_empty()).then(|| &self.search_value()[range])
    }

    fn scheme_bit(&self) -> u16 {
        if self.kind != "URL" {
            return NO_SCHEME;
        }
        self.search_value()
            .split_once("://")
            .and_then(|(scheme, _)| scheme_bit(scheme))
            .unwrap_or(0)
    }

    fn local(&self) -> Option<&LocalPath> {
        self.local.get_or_init(|| self.parse_local()).as_ref()
    }

    fn local_path(&self) -> Option<&str> {
        Some(&self.value[..self.value.len() - self.local()?.suffix])
    }

    fn local_path_key(&self) -> Option<&str> {
        let value = self.search_value();
        Some(&value[..value.len() - self.local()?.suffix])
    }

    fn local_dir(&self) -> Option<&str> {
        Some(&self.value[..self.local()?.parent_end?])
    }

    fn local_location(&self) -> Option<&str> {
        self.location
            .get_or_init(|| self.format_location())
            .as_deref()
    }

    fn format_location(&self) -> Option<String> {
        let path = self.local_path()?;
        let file = self.file_parts();
        let lines = file.lines?;
        // Without a directory, a single colon and number can be a host
        // and port. Anchors and compiler diagnostics are explicit.
        let bare = !path.contains(['/', '\\']);
        let root = if bare && file.column.is_none() {
            if self.value[path.len()..].starts_with(':') {
                return None;
            }
            // Retain that distinction after normalization, including for
            // bare #L ranges that would otherwise resemble port ranges.
            "./"
        } else {
            ""
        };
        // Do not normalize mixed positions (file.cs(3,2):7, x.rs:3#L5)
        // or turn a query, drive-relative name or URI into a location.
        let body = if windows_path(path) && path.as_bytes().get(1) == Some(&b':') {
            &path[2..]
        } else {
            path
        };
        let leaf = body.rsplit(['/', '\\']).next()?;
        if body.contains([':', '#', '?', '|', '<', '>'])
            || path.trim() != path
            || (bare && path.contains('@'))
            || leaf
                .strip_suffix(')')
                .and_then(|s| s.rsplit_once('('))
                .is_some_and(|(_, digits)| {
                    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit() || b == b',')
                })
        {
            return None;
        }
        // Quote the entire reference so the terminal sees one literal
        // target. Never rewrite a path with shell-specific escapes.
        let quote = if path.contains('"') {
            if path.contains('\'') {
                return None;
            }
            "'"
        } else if path.contains([
            ' ', '\'', '`', '(', ')', '[', ']', '{', '}', '「', '」', '“', '”',
        ]) {
            "\""
        } else {
            ""
        };
        let first = lines.first;
        Some(if let Some(column) = file.column {
            format!("{quote}{path}:{first}:{column}{quote}")
        } else if lines.last != first {
            format!("{quote}{root}{path}:{first}-{}{quote}", lines.last)
        } else {
            format!("{quote}{root}{path}:{first}{quote}")
        })
    }

    fn parse_local(&self) -> Option<LocalPath> {
        if self.kind != "Path" || !local_root(&self.value) {
            return None;
        }
        let file = self.file_parts();
        let suffix = if file.lines.is_some() {
            // All recognized coordinates are ASCII. Only their byte count
            // transfers to the original spelling: lowercasing İ adds a byte.
            self.search_value().len() - file.name.end
        } else {
            // A bare filename is admitted via a valid location. Don't
            // export a malformed address such as 127.0.0.1:7:3 as a file.
            if !self.value.contains(['/', '\\']) {
                return None;
            }
            0
        };
        let path = self.value.get(..self.value.len().checked_sub(suffix)?)?;
        let leaf = path.rsplit(['/', '\\']).next()?;
        if matches!(leaf, "" | "." | "..") {
            return None;
        }
        Some(LocalPath {
            suffix,
            parent_end: Self::local_parent_end(path),
        })
    }

    fn local_parent_end(path: &str) -> Option<usize> {
        // Work on the original spelling, including Windows paths on Unix.
        // A backslash can also escape a space in a Unix filename.
        let windows = windows_path(path);
        let backslash = windows || !path.contains('/');
        let separator = |c| c == '/' || (backslash && c == '\\');
        let (parent, _) = path.rsplit_once(separator)?;
        if path.starts_with("//") || path.starts_with(r"\\") {
            // Never turn a share root into a bare server name.
            let (host, tail) = parent.get(2..)?.split_once(separator)?;
            if matches!(host, "" | "." | "..")
                || matches!(tail.split(separator).next()?, "" | "." | "..")
            {
                return None;
            }
        }
        // Preserve the slash in / and C:\. A drive without its slash
        // would refer to the drive's current directory instead.
        if parent.is_empty() || (windows && parent.len() == 2) {
            return Some(parent.len() + 1);
        }
        Some(parent.len())
    }

    pub fn hint(&self, position: usize) -> String {
        let suffix = match self.origin {
            Origin::Grid => "",
            Origin::History => "  ·  History",
        };
        if position < 9 {
            format!("Alt+{}  ·  {}{suffix}", position + 1, self.kind)
        } else {
            format!("{}{suffix}", self.kind)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterError {
    Unavailable,
    TooLong,
    Type,
    Source,
    Scheme,
    Phrase,
    Extension,
    Filename,
    Directory,
    Path,
    Line,
    Column,
    Port,
    Host,
}

struct ExtensionGroup<'a> {
    exclude: bool,
    suffixes: Vec<&'a str>,
}

impl<'a> ExtensionGroup<'a> {
    fn parse(list: &'a str, exclude: bool) -> Option<Self> {
        let mut suffixes = Vec::new();
        for label in list.split([',', '，', '、']) {
            let suffix = label.strip_prefix('.').unwrap_or(label);
            // Lowercasing can add combining accents, including the dot of İ.
            if !suffix.split('.').all(|part| {
                part.chars().any(char::is_alphanumeric)
                    && part.chars().all(|ch| {
                        ch.is_alphanumeric()
                            || matches!(ch, '_' | '-' | '+' | '\u{0300}'..='\u{036f}')
                    })
            }) {
                return None;
            }
            suffixes.push(suffix);
        }
        Some(Self { exclude, suffixes })
    }

    fn matches(&self, leaf: &str) -> bool {
        // ".env" alone has no stem. "a.env" and ".local.env" do.
        self.suffixes.iter().any(|suffix| {
            leaf.strip_suffix(suffix)
                .is_some_and(|stem| stem.len() > 1 && stem.ends_with('.'))
        }) != self.exclude
    }
}

fn position(value: &str) -> Option<u32> {
    value
        .parse()
        .ok()
        .filter(|&n| n > 0 && !value.starts_with('+'))
}

/// Like file parts, offsets refer only to the folded search key. Keep
/// userinfo out of the host, never resolve it or infer a scheme's port.
#[derive(Default)]
struct Endpoint {
    host: std::ops::Range<usize>,
    port: Option<u16>,
}

fn endpoint(kind: &str, value: &str) -> Option<Endpoint> {
    let (start, server) = match kind {
        "Address" => (0, value),
        "URL" => {
            let (scheme, rest) = value.split_once("://")?;
            if scheme == "file" {
                return None;
            }
            let authority = rest.split(['/', '?', '#']).next()?;
            if authority.contains('\\') {
                return None;
            }
            let server = authority
                .split_once('@')
                .map_or(authority, |(_, host)| host);
            (scheme.len() + 3 + authority.len() - server.len(), server)
        }
        _ => return None,
    };
    let (start, host, port) = if kind == "Address" && server.parse::<IpAddr>().is_ok() {
        // A bare IPv6 address owns every colon, including its last one.
        (start, server, None)
    } else if let Some(inner) = server.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        let port = if tail.is_empty() {
            host.parse::<Ipv6Addr>().ok()?;
            None
        } else {
            Some(server.parse::<SocketAddrV6>().ok()?.port())
        };
        (start + 1, host.split('%').next()?, port)
    } else {
        let (host, port) = match server.split_once(':') {
            Some((host, port)) if !port.starts_with('+') => (host, Some(port.parse::<u16>().ok()?)),
            Some(_) => return None,
            None => (server, None),
        };
        if host.is_empty() || host.contains(['@', '[', ']']) {
            return None;
        }
        // Port filters also accept URI reg-names outside our hostname
        // syntax. Don't expose those as hosts, or drop an explicit port.
        let host = if named_host(host, false) { host } else { "" };
        (start, host, port)
    };
    Some(Endpoint {
        host: start..start + host.len(),
        port: port.filter(|&n| n != 0),
    })
}

fn named_host(text: &str, allow_wildcard: bool) -> bool {
    text.strip_suffix('.')
        .unwrap_or(text)
        .split('.')
        .all(|label| {
            !label.is_empty()
                && label.chars().all(|ch| {
                    ch.is_alphanumeric()
                        || matches!(ch, '-' | '_' | '\u{0300}'..='\u{036f}')
                        || (allow_wildcard && ch == '*')
                })
        })
}

fn host_pattern(text: &str) -> Option<&str> {
    if !text.contains(':') {
        return named_host(text, true).then_some(text);
    }
    let ip = text
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(text);
    // Reject a pasted host:port, including *:443, even in exclusions.
    let wildcard = ip.contains('*')
        && ip.matches(':').count() >= 2
        && ip
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.' | b'*'));
    (wildcard || ip.parse::<Ipv6Addr>().is_ok()).then_some(ip)
}

#[derive(Clone, Copy)]
struct PositionRange {
    first: u32,
    last: u32,
}

impl PositionRange {
    fn single(number: u32) -> Self {
        Self {
            first: number,
            last: number,
        }
    }

    fn parse(text: &str, separator: &str) -> Option<Self> {
        let Some((first, last)) = text.split_once(separator) else {
            return position(text).map(Self::single);
        };
        let (first, last) = (position(first)?, position(last)?);
        (first <= last).then_some(Self { first, last })
    }

    fn overlaps(self, other: Self) -> bool {
        self.first <= other.last && other.first <= self.last
    }
}

struct PositionGroup {
    exclude: bool,
    ranges: Vec<PositionRange>,
}

impl PositionGroup {
    fn parse(list: &str, exclude: bool, max: u32) -> Option<Self> {
        let ranges = list
            .split([',', '，', '、'])
            .map(|part| PositionRange::parse(part, "-").filter(|range| range.last <= max))
            .collect::<Option<_>>()?;
        Some(Self { exclude, ranges })
    }

    fn matches(&self, position: Option<PositionRange>) -> bool {
        position.is_some_and(|span| self.ranges.iter().any(|range| range.overlaps(span)))
            != self.exclude
    }
}

// Inspect only the lowercased search key. Never rewrite what gets copied.
#[derive(Default)]
struct FileParts {
    // Skip the scheme, authority or Windows root. The last separator
    // before the filename is included, even when the path ends there.
    dir_start: usize,
    name: std::ops::Range<usize>,
    lines: Option<PositionRange>,
    column: Option<u32>,
}

impl FileParts {
    fn directory_matches(&self, value: &str, kind: &str, pattern: &WildcardPattern<'_>) -> bool {
        value[self.dir_start..self.name.start]
            .split(|c| c == '/' || (kind == "Path" && c == '\\'))
            .any(|part| !matches!(part, "." | "..") && pattern.matches(part))
    }
}

fn file_parts(kind: &str, value: &str) -> FileParts {
    if kind == "URL" || (kind == "Path" && value.starts_with(crate::artifact_uri::PREFIX)) {
        // Only a complete fragment on a nonempty filename can supply a
        // location. Ports and numbers inside a query are not diagnostics.
        let (path, fragment) = value.split_once('#').unwrap_or((value, ""));
        let (path, dir_start) = if kind == "URL" {
            let path = path.split_once('?').map_or(path, |(path, _)| path);
            let Some((_, tail)) = path
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('/'))
            else {
                return FileParts::default();
            };
            // A file URL may also have a drive root, e.g. file:///C:/.
            let tail = if path.starts_with("file://")
                && matches!(tail.as_bytes(), [b'a'..=b'z', b':', b'/', ..])
            {
                &tail[3..]
            } else {
                tail
            };
            (path, path.len() - tail.len())
        } else {
            (path, "sandbox:".len())
        };
        let start = path.rfind('/').map_or(0, |slash| slash + 1);
        let lines = fragment
            .strip_prefix('l')
            .filter(|_| start < path.len())
            .and_then(|range| PositionRange::parse(range, "-l"));
        return FileParts {
            dir_start,
            name: start..path.len(),
            lines,
            column: None,
        };
    }
    if kind != "Path" {
        return FileParts::default();
    }
    let leaf = value.rsplit(['/', '\\']).next().unwrap_or_default();
    let start = value.len() - leaf.len();
    let dir_start = if let Some(unc) = value.strip_prefix(r"\\") {
        unc.split_once('\\')
            .map_or(start, |(_, tail)| value.len() - tail.len())
    } else if windows_path(value) {
        3 // Drive letter, colon and separator.
    } else {
        0
    };
    let (name, lines, column) = match local_line_range(value, leaf) {
        Some((name, lines)) => (name, Some(lines), None),
        None => local_file_parts(leaf, start == 0),
    };
    FileParts {
        dir_start,
        name: start..start + name.len(),
        lines,
        column,
    }
}

// The picker also labels sandbox: links as paths. Skip URIs and host:path
// references, but preserve drive roots and UNC paths. A plain //host/share
// can be a UNC path. Userinfo, ports and queries indicate a URL instead.
fn local_root(value: &str) -> bool {
    if value
        .split_once(['/', '\\'])
        .is_some_and(|(root, _)| root.contains(':') && !windows_path(value))
    {
        return false;
    }
    if let Some(rest) = value.strip_prefix("//") {
        let authority = rest.split_once('/').map_or(rest, |(host, _)| host);
        if !authority.is_empty() && (authority.contains(['@', ':', '#']) || rest.contains('?')) {
            return false;
        }
    }
    true
}

// Require an explicit path. A bare sibling such as app.rs:80-90 could be
// a host with a port range. Only a complete :start-end is a line range.
fn local_line_range<'a>(value: &str, leaf: &'a str) -> Option<(&'a str, PositionRange)> {
    if value.len() == leaf.len() {
        return None;
    }
    let (name, range) = leaf.split_once(':')?;
    if !range.contains('-')
        || matches!(name, "" | "." | "..")
        || name.contains(['?', '#'])
        || diagnostic_location(name).is_some()
        || !local_root(value)
    {
        return None;
    }
    Some((name, PositionRange::parse(range, "-")?))
}

fn local_file_parts(mut leaf: &str, bare: bool) -> (&str, Option<PositionRange>, Option<u32>) {
    if let Some((name, fragment)) = leaf.rsplit_once("#l") {
        if let Some(lines) = PositionRange::parse(fragment, "-l") {
            // A second marker must not turn a rejected :12-16#L8 into
            // a line-8 match or a partially stripped path.
            if name.rsplit_once(':').is_some_and(|(_, range)| {
                range.contains('-') && range.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            }) {
                return (leaf, None, None);
            }
            return (
                name,
                (!name.is_empty() && !name.contains('#')).then_some(lines),
                None,
            );
        }
    }
    if let Some((name, line, column)) = diagnostic_location(leaf) {
        return (name, Some(PositionRange::single(line)), column);
    }
    // Preserve the filename filter's treatment of numeric suffixes, even
    // for tools that report zero. Only complete, positive coordinates supply
    // a line. Never reinterpret a malformed column as the line number.
    let mut line = None;
    let mut column = None;
    let mut valid = true;
    for _ in 0..2 {
        let Some((name, number)) = leaf.rsplit_once(':') else {
            break;
        };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        // A lone number is a line. Only the second suffix we consume
        // proves that the first one was an explicit column.
        column = line;
        line = position(number);
        valid &= line.is_some();
        leaf = name;
    }
    // Two numeric suffixes after a bare IP can be a malformed address.
    // An explicit path such as ./127.0.0.1:8:3 is unambiguous.
    if !valid
        || leaf.is_empty()
        || leaf.contains([':', '#', '?'])
        || (bare && column.is_some() && leaf.parse::<std::net::Ipv4Addr>().is_ok())
    {
        return (leaf, None, None);
    }
    (leaf, line.map(PositionRange::single), column)
}

// Split once per query term, never once per directory in a deep path.
// A missing suffix means an exact match, an empty one means a trailing '*'.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct WildcardPattern<'a> {
    prefix: &'a str,
    suffix: Option<&'a str>,
    middle: Vec<&'a str>,
    exclude: bool,
}

impl<'a> WildcardPattern<'a> {
    fn new(pattern: &'a str, exclude: bool) -> Self {
        let mut parts = pattern.split('*');
        Self {
            prefix: parts.next().unwrap_or_default(),
            suffix: parts.next_back(),
            middle: parts.filter(|part| !part.is_empty()).collect(),
            exclude,
        }
    }

    fn accepts(patterns: &[Self], value: &str) -> bool {
        patterns
            .iter()
            .all(|pattern| pattern.matches(value) != pattern.exclude)
    }

    // Anchor both ends before consuming the middle fragments from left to
    // right. '*' is the only metacharacter. No regex or backtracking is needed.
    fn matches(&self, part: &str) -> bool {
        if part.is_empty() {
            return false;
        }
        let Some(suffix) = self.suffix else {
            return part == self.prefix;
        };
        let Some(mut text) = part
            .strip_prefix(self.prefix)
            .and_then(|s| s.strip_suffix(suffix))
        else {
            return false;
        };
        // The last fragment needs no offset. In particular, */src/* is
        // just a substring check, even across long, deeply nested paths.
        let Some((&last, middle)) = self.middle.split_last() else {
            return true;
        };
        for &fragment in middle {
            let Some((_, after)) = text.split_once(fragment) else {
                return false;
            };
            text = after;
        }
        text.contains(last)
    }
}

// Both standalone phrases and name:"two words" consume one entire term.
fn quoted_term(text: &str) -> Option<(&str, &str)> {
    let first = text.chars().next()?;
    let close = crate::artifact_uri::closing_bracket(first).unwrap_or(first);
    let (phrase, after) = text[first.len_utf8()..].split_once(close)?;
    (!phrase.trim().is_empty() && (after.is_empty() || after.starts_with(char::is_whitespace)))
        .then_some((phrase, after.trim_start()))
}

pub(crate) struct QuickSelect {
    items: Vec<Item>,
    seen: HashSet<Arc<str>>,
    visible: Vec<usize>,
    remaining: usize,
    limited: bool,
    error: Option<FilterError>,
}

impl QuickSelect {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            seen: HashSet::new(),
            visible: Vec::new(),
            remaining: MAX_BYTES,
            limited: false,
            error: None,
        }
    }

    /// A refresh that lost its displayed frame must not retain old copy
    /// targets or claim that a valid filter failed to match anything.
    pub fn unavailable() -> Self {
        Self {
            error: Some(FilterError::Unavailable),
            remaining: 0,
            ..Self::new()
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
        self.scan_source(text, std::iter::empty(), Origin::Grid);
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
        self.scan_source(text, hidden, Origin::History);
    }

    // Visit the displayed grid first. When a value is repeated in older
    // output, the first admitted occurrence keeps its origin and position.
    fn scan_source(
        &mut self,
        text: &str,
        hidden: impl DoubleEndedIterator<Item = std::ops::Range<usize>>,
        origin: Origin,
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
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut rest = line;
            while !rest.is_empty() {
                if self.items.len() == MAX_ITEMS {
                    self.limited = true;
                    return;
                }
                let before = rest;
                rest = rest.trim_start_matches(separator);
                let Some(first) = rest.chars().next() else {
                    break;
                };
                if let Some(after) = skip_log_word(rest) {
                    rest = after;
                    continue;
                }
                // Preserve punctuation within visible artifacts. Generic word
                // splitting would truncate a name at e.g. a full-width '('.
                let prev = before[..before.len() - rest.len()].chars().next_back();
                let Some((value, kind, after)) =
                    next_token(rest, first, prev, before.len() == line.len())
                else {
                    break;
                };
                if let Some(tail) = interrupted_authority(value, after) {
                    self.limited |= rest.len() - tail.len() > MAX_VALUE;
                    rest = tail;
                    continue;
                }
                rest = after;
                if value.is_empty() || value.len() > MAX_VALUE {
                    self.limited |= value.len() > MAX_VALUE;
                    continue;
                }
                let Some(kind) = kind.or_else(|| classify(value)) else {
                    continue;
                };
                if self.seen.contains(value) || has_invisible_text(value) {
                    continue;
                }
                // Allocate the complete key once for ASCII paths and URLs.
                // Unicode lowercase mappings can expand, e.g. dotted I.
                let mut search = String::with_capacity(kind.len() + 1 + value.len());
                search.push_str(kind);
                search.push(' ');
                search.push_str(value);
                if search.is_ascii() {
                    search.make_ascii_lowercase();
                } else {
                    search = search.to_lowercase();
                }
                let value: Arc<str> = value.into();
                self.seen.insert(value.clone());
                self.visible.push(self.items.len());
                self.items.push(Item {
                    kind,
                    origin,
                    search,
                    file: OnceCell::new(),
                    local: OnceCell::new(),
                    location: OnceCell::new(),
                    endpoint: OnceCell::new(),
                    value,
                });
            }
        }
    }

    /// Only the visible index changes when the user types. Pointer identity
    /// stays attached to the original item through filtering and navigation.
    pub fn filter(&mut self, query: &str) {
        self.visible.clear();
        if self.error == Some(FilterError::Unavailable) {
            return;
        }
        // Match GtkEntry's character limit before trimming or case folding.
        // A truncated exclusion can otherwise turn into a valid wider query.
        if query.len() > MAX_FILTER_CHARS && query.chars().nth(MAX_FILTER_CHARS).is_some() {
            self.error = Some(FilterError::TooLong);
            return;
        }
        self.error = None;
        if query.trim().is_empty() {
            self.visible.extend(0..self.items.len());
            return;
        }
        let lowercase;
        let query = if query.is_ascii() && !query.bytes().any(|b| b.is_ascii_uppercase()) {
            query
        } else {
            lowercase = query.to_lowercase();
            &lowercase
        };
        // Each term narrows the current set, including exclusions. Parse all
        // labels before complementing a group so a typo can never widen a copy.
        let mut allowed = ALL_KINDS;
        let mut origins = Origin::Grid as u16 | Origin::History as u16;
        let mut schemes = ALL_SCHEMES;
        let mut words = Vec::new();
        let mut phrases = Vec::new();
        let mut extensions = Vec::new();
        let mut names = Vec::new();
        let mut directories = Vec::new();
        let mut paths = Vec::new();
        let mut lines = Vec::new();
        let mut columns = Vec::new();
        let mut ports = Vec::new();
        let mut hosts = Vec::new();
        let mut rest = query.trim_start();
        while let Some(first) = rest.chars().next() {
            if matches!(first, '"' | '“' | '「' | '『') {
                let Some((phrase, after)) = quoted_term(rest) else {
                    self.error = Some(FilterError::Phrase);
                    return;
                };
                phrases.push(phrase);
                rest = after;
                continue;
            }
            let input = rest;
            let (token, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            rest = after.trim_start();
            let exclude = token.starts_with('-');
            let Some((field, list)) = token
                .strip_prefix('-')
                .unwrap_or(token)
                .split_once([':', '：'])
            else {
                words.push(token);
                continue;
            };
            let component = match field {
                "name" | "文件名" => Some((&mut names, FilterError::Filename)),
                "dir" | "目录" => Some((&mut directories, FilterError::Directory)),
                "path" | "路径" => Some((&mut paths, FilterError::Path)),
                "host" | "主机" => Some((&mut hosts, FilterError::Host)),
                _ => None,
            };
            if let Some((patterns, error)) = component {
                let pattern = if list.starts_with(['"', '“', '「', '『']) {
                    let Some((pattern, tail)) = quoted_term(&input[token.len() - list.len()..])
                    else {
                        self.error = Some(error);
                        return;
                    };
                    rest = tail;
                    pattern
                } else {
                    list
                };
                let pattern = if error == FilterError::Host {
                    host_pattern(pattern)
                } else {
                    // The scanner rejects invisible text. An exclusion with
                    // such text could silently leave every value eligible.
                    (!pattern.is_empty()
                        && !has_invisible_text(pattern)
                        && !pattern.contains(['?', '"', '“', '”', '「', '」', '『', '』'])
                        && (error == FilterError::Path || !pattern.contains(['/', '\\'])))
                    .then_some(pattern)
                };
                let Some(pattern) = pattern else {
                    self.error = Some(error);
                    return;
                };
                patterns.push(WildcardPattern::new(pattern, exclude));
                continue;
            }
            let numeric = match field {
                "line" | "行号" => Some((&mut lines, FilterError::Line, u32::MAX)),
                "col" | "列号" => Some((&mut columns, FilterError::Column, u32::MAX)),
                "port" | "端口" => Some((&mut ports, FilterError::Port, u32::from(u16::MAX))),
                _ => None,
            };
            if let Some((groups, error, max)) = numeric {
                let Some(group) = PositionGroup::parse(list, exclude, max) else {
                    self.error = Some(error);
                    return;
                };
                groups.push(group);
                continue;
            }
            if matches!(field, "ext" | "后缀" | "扩展名") {
                let Some(group) = ExtensionGroup::parse(list, exclude) else {
                    self.error = Some(FilterError::Extension);
                    return;
                };
                extensions.push(group);
                continue;
            }
            let (allowed_labels, mask, error) = match field {
                "source" | "来源" => (
                    &mut origins,
                    label_mask(list, exclude, origin_bit),
                    FilterError::Source,
                ),
                "type" | "类型" => (
                    &mut allowed,
                    label_mask(list, exclude, kind_bit),
                    FilterError::Type,
                ),
                "scheme" | "协议" => (
                    &mut schemes,
                    label_mask(list, exclude, scheme_bit),
                    FilterError::Scheme,
                ),
                _ => {
                    words.push(token);
                    continue;
                }
            };
            let Some(mask) = mask else {
                self.error = Some(error);
                return;
            };
            *allowed_labels &= mask;
        }
        if allowed == 0 || origins == 0 || schemes == 0 {
            return;
        }
        words.sort_unstable();
        words.dedup();
        phrases.sort_unstable();
        phrases.dedup();
        names.sort_unstable();
        names.dedup();
        directories.sort_unstable();
        directories.dedup();
        paths.sort_unstable();
        paths.dedup();
        hosts.sort_unstable();
        hosts.dedup();
        self.visible
            .extend(self.items.iter().enumerate().filter_map(|(id, item)| {
                if origins & item.origin as u16 == 0
                    || (allowed != ALL_KINDS
                        && kind_bit(item.kind).is_none_or(|bit| allowed & bit == 0))
                    || (schemes != ALL_SCHEMES && schemes & item.scheme_bit() == 0)
                {
                    return None;
                }
                let value = item.search_value();
                if !ports.is_empty() || !hosts.is_empty() {
                    let server = item.endpoint();
                    let host = &value[server.host.clone()];
                    let port = server
                        .port
                        .map(|number| PositionRange::single(number.into()));
                    if !ports.iter().all(|group| group.matches(port))
                        || !WildcardPattern::accepts(&hosts, host)
                    {
                        return None;
                    }
                }
                // Match exactly the spelling eligible for Copy paths, ignoring
                // case. An exclusion alone keeps URLs and other non-files.
                if !paths.is_empty() {
                    let path = item.local_path_key().unwrap_or_default();
                    if !WildcardPattern::accepts(&paths, path) {
                        return None;
                    }
                }
                if !extensions.is_empty()
                    || !names.is_empty()
                    || !lines.is_empty()
                    || !columns.is_empty()
                    || !directories.is_empty()
                {
                    let file = item.file_parts();
                    let leaf = &value[file.name.clone()];
                    if !lines.iter().all(|group| group.matches(file.lines))
                        || !columns
                            .iter()
                            .all(|group| group.matches(file.column.map(PositionRange::single)))
                        || !extensions.iter().all(|group| group.matches(leaf))
                        || !WildcardPattern::accepts(&names, leaf)
                        || directories.iter().any(|pattern| {
                            file.directory_matches(value, item.kind, pattern) == pattern.exclude
                        })
                    {
                        return None;
                    }
                }
                // Quoted terms match only text that would reach the clipboard.
                (words.iter().all(|word| item.search.contains(*word))
                    && phrases.iter().all(|phrase| value.contains(*phrase)))
                .then_some(id)
            }));
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn results(&self) -> impl ExactSizeIterator<Item = (usize, &Item)> {
        self.visible.iter().map(|&id| (id, &self.items[id]))
    }

    pub fn filter_error(&self) -> Option<&'static str> {
        match self.error? {
            FilterError::Unavailable => Some("Snapshot unavailable"),
            FilterError::TooLong => Some("Filter too long"),
            FilterError::Line => Some("Invalid line"),
            FilterError::Column => Some("Invalid column"),
            FilterError::Port => Some("Invalid port"),
            FilterError::Host => Some("Invalid host"),
            FilterError::Filename => Some("Invalid filename"),
            FilterError::Directory => Some("Invalid directory"),
            FilterError::Path => Some("Invalid path"),
            FilterError::Type => Some("Invalid type"),
            FilterError::Source => Some("Invalid source"),
            FilterError::Scheme => Some("Invalid scheme"),
            FilterError::Phrase => Some("Invalid phrase"),
            FilterError::Extension => Some("Invalid extension"),
        }
    }

    pub fn filter_hint(&self) -> Option<&'static str> {
        match self.error? {
            FilterError::Unavailable => {
                Some("Cannot read the displayed terminal. Press F5 to retry.")
            }
            FilterError::TooLong => Some(
                "Use at most 2,048 characters. Check the end of pasted filters for missing text.",
            ),
            FilterError::Line => Some("Try line:7,12-20 or -行号：8-10"),
            FilterError::Column => Some("Try col:3,5-8 or -列号：2-4"),
            FilterError::Port => Some("Try port:443,3000-3100 or -端口：22 · Use 1–65535"),
            FilterError::Host => Some("Try host:example.org port:443 or -主机：*.example.org"),
            FilterError::Filename => {
                Some("Try name:main.rs or -文件名：*.test.* · Only * is a wildcard")
            }
            FilterError::Directory => {
                Some("Try dir:src or -目录：test* · Match one directory name at any depth")
            }
            FilterError::Path => {
                Some("Try path:src/* or -路径：*/tests/* · Match a whole local path with *")
            }
            FilterError::Type => Some("Try type:path,url or -类型：地址、哈希"),
            FilterError::Source => Some("Try source:grid, source:history or -来源：历史"),
            FilterError::Scheme => Some(
                "Try scheme:https,ssh or -协议：http · Use http, https, ws, wss, ssh, git, git+ssh, ftp, sftp or file",
            ),
            FilterError::Extension => Some("Try ext:rs,md or -后缀：tar.gz"),
            FilterError::Phrase => Some("Use paired quotes around a phrase, e.g. “年度 报告”"),
        }
    }

    pub fn status(&self) -> String {
        let scope = if self.limited {
            " · Limited snapshot"
        } else {
            ""
        };
        if let Some(error) = self.filter_error() {
            return format!("{error}{scope}");
        }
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

    pub fn has_paths(&self) -> bool {
        self.results().any(|(_, item)| item.local().is_some())
    }

    pub fn has_locations(&self) -> bool {
        self.results()
            .any(|(_, item)| item.local_location().is_some())
    }

    pub fn has_dirs(&self) -> bool {
        self.results()
            .any(|(_, item)| item.local().is_some_and(|path| path.parent_end.is_some()))
    }

    pub fn has_hosts(&self) -> bool {
        self.results()
            .any(|(_, item)| !item.endpoint().host.is_empty())
    }

    /// Copy only the same lowercased host that host: matches. Never apply
    /// these offsets to the original URL: folding its userinfo may add bytes.
    pub fn copy_hosts(&self) -> Option<String> {
        self.copy_distinct(Item::host)
    }

    /// Deduplicate only after filtering and stripping recognized coordinates.
    /// No filesystem lookup, URI decoding or shell escaping is involved.
    pub fn copy_paths(&self) -> Option<String> {
        self.copy_distinct(Item::local_path)
    }

    /// Normalize first, so equivalent anchors and compiler diagnostics
    /// share one row without collapsing different positions in the file.
    pub fn copy_locations(&self) -> Option<String> {
        self.copy_distinct(Item::local_location)
    }

    /// A sibling filename without a separator has no explicit parent.
    pub fn copy_dirs(&self) -> Option<String> {
        self.copy_distinct(Item::local_dir)
    }

    fn copy_distinct(&self, extract: fn(&Item) -> Option<&str>) -> Option<String> {
        let mut seen = HashSet::new();
        let values: Vec<_> = self
            .results()
            .filter_map(|(_, item)| extract(item))
            .filter(|value| seen.insert(*value))
            .collect();
        (!values.is_empty()).then(|| values.join("\n"))
    }

    /// Only original, visible values belong in the JSON array. Do not
    /// overwrite the clipboard with [] while a filter is incomplete.
    pub fn copy_json(&self) -> Option<String> {
        if self.visible.is_empty() {
            return None;
        }
        let values: Vec<&str> = self
            .results()
            .map(|(_, item)| item.value.as_ref())
            .collect();
        serde_json::to_string(&values).ok()
    }

    pub fn copy_all(&self) -> Option<String> {
        let separators = self.visible.len().checked_sub(1)?;
        let bytes = self
            .results()
            .map(|(_, item)| item.value.len())
            .sum::<usize>();
        let mut text = String::with_capacity(bytes + separators);
        for (pos, (_, item)) in self.results().enumerate() {
            if pos != 0 {
                text.push('\n');
            }
            text.push_str(&item.value);
        }
        Some(text)
    }
}

// Validate the full list before applying an exclusion. A typo in the
// last label must never expose other values to a bulk copy.
fn label_mask(list: &str, exclude: bool, bit: impl Fn(&str) -> Option<u16>) -> Option<u16> {
    let mut group = 0;
    for label in list.split([',', '，', '、']) {
        group |= bit(label)?;
    }
    Some(if exclude { !group } else { group })
}

fn origin_bit(label: &str) -> Option<u16> {
    match label {
        "grid" | "screen" | "屏幕" | "网格" => Some(Origin::Grid as u16),
        "history" | "历史" => Some(Origin::History as u16),
        _ => None,
    }
}

const ALL_KINDS: u16 = 0b11111;

fn kind_bit(label: &str) -> Option<u16> {
    match label {
        "Path" | "path" | "路径" => Some(1),
        "URL" | "url" | "网址" | "链接" => Some(2),
        "Address" | "address" | "地址" => Some(4),
        "Hash" | "hash" | "哈希" => Some(8),
        "UUID" | "uuid" | "标识符" => Some(16),
        _ => None,
    }
}

fn separator(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '<'
            | '>'
            | '|'
            | '，'
            | '。'
            | '；'
            | '、'
            | '：'
            | '（'
            | '）'
            | '【'
            | '】'
            | '“'
            | '”'
            | '「'
            | '」'
            | '《'
            | '》'
            | '『'
            | '』'
    )
}

fn quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '\x60')
}

// Only schemes already admitted by the URL scanner can be queried. Reserve
// one bit for non-URLs so -scheme:http keeps paths and bare addresses.
const URL_SCHEMES: [&str; 10] = [
    "https", "http", "ws", "wss", "ssh", "git", "git+ssh", "ftp", "sftp", "file",
];
const NO_SCHEME: u16 = 1 << URL_SCHEMES.len();
const ALL_SCHEMES: u16 = (NO_SCHEME << 1) - 1;

fn scheme_bit(label: &str) -> Option<u16> {
    URL_SCHEMES
        .iter()
        .position(|s| label.eq_ignore_ascii_case(s))
        .map(|index| 1 << index)
}

fn network_scheme(scheme: &str) -> bool {
    !scheme.eq_ignore_ascii_case("file") && scheme_bit(scheme).is_some()
}

// Prose or shell punctuation can split userinfo, e.g. https://name:'pw'@host.
// Never offer the username as a host, the password as a separate address, or
// a newly joined URL containing both. Inspect the suffix before applying the
// per-value limit, even if the @ is beyond it. A slash ends the lookahead so
// adjacent URLs cannot repeatedly scan the same line.
fn interrupted_authority<'a>(value: &str, after: &'a str) -> Option<&'a str> {
    let first = after.chars().next()?;
    if matches!(first, ' ' | '\t') {
        return None;
    }
    // A protocol-relative URL can otherwise leave a username and a
    // password-shaped path as two separately copyable file candidates.
    let authority = if let Some(authority) = value.strip_prefix("//") {
        authority
    } else {
        let (scheme, authority) = value.split_once("://")?;
        network_scheme(scheme).then_some(authority)?
    };
    if authority.contains(['/', '?', '#']) {
        return None;
    }
    // A separately quoted password can itself contain spaces. The next
    // token would consume through this same closing quote in any case.
    let after = if quote(first) {
        after[1..]
            .split_once(first)
            .filter(|(_, tail)| tail.starts_with('@'))
            .map_or(after, |(_, tail)| tail)
    } else {
        after
    };
    let continuation = after
        .split([' ', '\t', '/', '?', '#', '|', '<', '>'])
        .next()?;
    let suffix = &after[continuation.rfind('@')?..];
    Some(&suffix[suffix.find(separator).unwrap_or(suffix.len())..])
}

// A token that failed artifact validation must still consume its whole
// wrapper. The classifier below rejects the full invalid URI, without
// offering an apparent path from the middle of the destination.
fn next_token(
    text: &str,
    first: char,
    prev: Option<char>,
    line_start: bool,
) -> Option<(&str, Option<&'static str>, &str)> {
    use crate::artifact_uri::{take, visible_uri, wrapped_body};
    let diagnostic = line_start && prev.is_none_or(char::is_whitespace);
    if diagnostic {
        if let Some((path, after)) = windows_diagnostic(text) {
            return Some((path, Some("Path"), after));
        }
    }
    if let Some((uri, after)) = take(text, prev) {
        return Some((uri, Some("Path"), after));
    }
    if let Some((left, right, body)) = wrapped_body(text, prev) {
        let (target, after) = wrapped_target(body, left, right, true)?;
        let target = crate::artifact_uri::markdown_destination(target);
        if let Some(inner) = target.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
            let kind = (visible_uri(&body[1..], Some('<'), false) == Some(inner)).then_some("Path");
            return Some((inner, kind, after));
        }
        return Some((target, None, after));
    }
    if quote(first) {
        // An unterminated quote must not turn a prefix into a match.
        let (token, after) = text[first.len_utf8()..].split_once(first)?;
        let kind = diagnostic_kind(token, followed_by_colon(after));
        return Some((token, kind, after));
    }
    // The generic separator pass consumed an opening CJK quote. Treat
    // only path-led text as a single filename, leaving quoted prose and
    // Markdown to the normal tokenizer. Never fall back to a clipped name.
    if let Some(left @ ('“' | '「' | '『')) = prev {
        let right = crate::artifact_uri::closing_bracket(left)?;
        let head = text.split(separator).next()?;
        let windows = windows_path(head);
        if windows || path_tail(head).is_some() {
            // A Windows directory can end with a backslash before the quote.
            let (token, after) = wrapped_target(text, left, right, !windows)?;
            return Some((token, None, after));
        }
    }
    let (token, after) = text.split_at(word_end(text));
    if diagnostic {
        if let Some(location) = grep_location(token) {
            return Some((location, Some("Path"), &text[location.len() + 1..]));
        }
    }
    let value = unquote(token);
    let kind = diagnostic_kind(value, token.ends_with("):") || followed_by_colon(after));
    Some((value, kind, after))
}

fn followed_by_colon(after: &str) -> bool {
    after.trim_start().starts_with([':', '：'])
}

// A bare dotted call like console.log(1) is ambiguous. Require a diagnostic
// colon for sibling files. Leave absolute paths and URIs to classify.
fn diagnostic_kind(value: &str, colon: bool) -> Option<&'static str> {
    (value.ends_with(')')
        && !value.starts_with(r"\\")
        && !value.contains(['/', ':', '='])
        && (colon || value.contains('\\'))
        && diagnostic_location(value.rsplit('\\').next()?).is_some())
    .then_some("Path")
}

// Compilers often leave Windows paths with spaces unquoted. Only look
// ahead once, at the beginning of a line, up to the diagnostic colon.
fn windows_diagnostic(text: &str) -> Option<(&str, &str)> {
    // Parallel MSBuild jobs prefix each diagnostic with e.g. "12>".
    let text = text
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .strip_prefix('>')
        .map_or(text, str::trim_start);
    if !windows_path(text) {
        return None;
    }
    let rest = text.get(2..)?;
    let (path, after) = text.split_at(2 + rest.find([':', '：'])?);
    let path = path.trim_end();
    // Prefer separate entries when the first word is already a file
    // or a complete location followed by a second diagnostic.
    if let Some((first, _)) = path.split_once(' ') {
        let leaf = first.rsplit(['/', '\\']).next()?;
        if leaf
            .rsplit_once('.')
            .is_some_and(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
        {
            return None;
        }
    }
    if path.contains(['\t', '|', '"', '<', '>', '*', '?'])
        || [" /", " \\", " ./", " .\\", " ../", " ..\\", "\\ ", "/ "]
            .iter()
            .any(|s| path.contains(s))
    {
        return None;
    }
    diagnostic_location(path.rsplit(['/', '\\']).next()?)?;
    Some((path, after.strip_prefix([':', '：'])?))
}

// Consume one complete destination, leaving any adjacent link for the
// next iteration. Balanced parentheses and escaped delimiters are data.
fn wrapped_target(
    body: &str,
    left: char,
    right: char,
    backslash_escapes: bool,
) -> Option<(&str, &str)> {
    let mut depth = 0;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
        if !escaped {
            if c == right {
                if depth == 0 {
                    return Some((&body[..i], &body[i + c.len_utf8()..]));
                }
                depth -= 1;
            } else if c == left {
                depth += 1;
            }
        }
        escaped = backslash_escapes && c == '\\' && !escaped;
    }
    None
}

/// Shell quoting is recognized at token boundaries. An apostrophe in
/// "can't open" or in a filename must not swallow the rest of the line.
fn word_end(text: &str) -> usize {
    let mut previous = '\0';
    let mut escaped = false;
    let mut path = false;
    let mut nested = Vec::new();
    for (offset, ch) in text.char_indices() {
        // Only scan a potential label at an unescaped opening bracket.
        // This keeps runs of escaped brackets linear in the input size.
        if offset > 0
            && !escaped
            && matches!(ch, '[' | '(')
            && (text[offset + 1..].starts_with(crate::artifact_uri::PREFIX)
                || (!path
                    && ch == '['
                    && crate::artifact_uri::markdown_body(&text[offset..]).is_some()))
        {
            return offset;
        }
        let in_word = ch == '\'' && !matches!(previous, '=' | ':' | '(' | '[' | '{' | ',');
        // After a directory separator, CJK brackets can be part of the
        // filename. Keep paired delimiters but stop at the outer prose wrapper.
        if path && !ch.is_ascii() && separator(ch) {
            if nested.last() == Some(&ch) {
                nested.pop();
            } else if let Some(close) = crate::artifact_uri::closing_bracket(ch) {
                if text[offset + ch.len_utf8()..].starts_with(crate::artifact_uri::PREFIX) {
                    return offset;
                }
                nested.push(close);
            } else {
                return offset;
            }
        } else if (separator(ch) && !(escaped && ch == ' ' && !windows_path(text)))
            || (quote(ch) && !in_word)
        {
            return offset;
        }
        path |= matches!(ch, '/' | '\\');
        escaped = ch == '\\' && !escaped;
        previous = ch;
    }
    text.len()
}

/// Strip prose and shell punctuation only at the boundary. An internal
/// query, anchor, balanced URL parentheses or IPv6 brackets are data.
fn unquote(token: &str) -> &str {
    let mut value = token.trim_start_matches(['(', '{']);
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

fn has_invisible_text(text: &str) -> bool {
    text.chars().any(|ch| {
        ch.is_control()
            || ch == '\u{fffd}'
            || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
    })
}

fn diagnostic_file(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !name.contains([':', '#', '?', '='])
        && extension.bytes().any(|b| b.is_ascii_alphabetic())
        && extension
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
}

// rg -n and git grep can attach the match directly to the coordinates.
// Only separate an unquoted, line-leading path with a directory component:
// a dotted hostname and a port are otherwise indistinguishable from a file.
fn grep_location(token: &str) -> Option<&str> {
    let local = if token.as_bytes().get(1) == Some(&b':') && windows_path(token) {
        &token[2..]
    } else {
        token
    };
    let (path, fields) = local.split_once(':')?;
    let (line, body) = fields.split_once(':')?;
    position(line)?;
    let body = match body.split_once(':') {
        Some((column, rest)) if column.bytes().all(|b| b.is_ascii_digit()) => {
            // A bare IPv6 address may start with a plausible column. Never
            // split it into two different, independently copyable values.
            if body.parse::<std::net::Ipv6Addr>().is_ok() {
                return None;
            }
            position(column)?;
            rest
        }
        _ => body,
    };
    let first = *body.as_bytes().first()?;
    // Only accept a digit-led match when the entire payload can stand on
    // its own. Extra coordinates and invalid ports stay ambiguous.
    if (first.is_ascii_digit()
        && body.parse::<std::net::Ipv4Addr>().is_err()
        && body.parse::<std::net::SocketAddrV4>().is_err()
        && !(body.len() == 36 && uuid::Uuid::try_parse(body).is_ok()))
        || matches!(first, b':' | b'+' | b'-')
        || path.starts_with(['(', '[', '{'])
        || (path.starts_with(r"\\") && !windows_path(path))
        || path.contains(['=', '#', '?'])
        || !diagnostic_file(path.rsplit_once(['/', '\\'])?.1)
        // Do not turn either side of an inadmissible token into a match.
        || has_invisible_text(token)
    {
        return None;
    }
    Some(&token[..token.len() - body.len() - 1])
}

// MSVC, Roslyn and tsc print file.ext(line[,column]). Reject malformed
// positions as a whole so filename filters never strip a partial suffix.
fn diagnostic_location(leaf: &str) -> Option<(&str, u32, Option<u32>)> {
    let (name, location) = leaf.strip_suffix(')')?.rsplit_once('(')?;
    if !diagnostic_file(name) {
        return None;
    }
    let (line, column) = match location.split_once(',') {
        Some((line, column)) => (line, Some(position(column)?)),
        None => (location, None),
    };
    Some((name, position(line)?, column))
}

fn windows_path(value: &str) -> bool {
    if let Some(unc) = value.strip_prefix(r"\\") {
        return unc.split_once('\\').is_some_and(|(host, share)| {
            !host.is_empty()
                && !host.contains(['/', ':', ' ', '\t'])
                && !matches!(host, "?" | ".")
                && !share.is_empty()
                && !share.starts_with('\\')
        });
    }
    matches!(
        value.as_bytes(),
        [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\' | b'/', ..]
    ) && value.as_bytes().get(1..4) != Some(b"://")
}

// Dates and fractions in prose are not path prefixes. A quoted directory
// prefix may end at the slash when the filename starts with a space.
fn path_tail(value: &str) -> Option<&str> {
    let (dir, tail) = value.split_once('/')?;
    (!dir.contains(['=', ':']) && !value.bytes().all(|b| b.is_ascii_digit() || b == b'/'))
        .then_some(tail)
}

// These whitespace-delimited log words lack the punctuation needed
// for paths, URLs or addresses. A hash or UUID can still be surrounded
// by parentheses or prose punctuation. Check its normal spelling before
// skipping it, and leave all oversized words to the regular limit check.
fn skip_log_word(text: &str) -> Option<&str> {
    let mut end = 0;
    let mut decorated = false;
    for byte in text.bytes().take(MAX_VALUE + 1) {
        match byte {
            b' ' | b'\t' => break,
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' => {}
            b'+' | b'#' | b'!' | b';' | b',' | b'(' | b')' | b'{' | b'}' => decorated = true,
            _ => return None,
        }
        end += 1;
    }
    if end == 0 || end > MAX_VALUE {
        return None;
    }
    let word = &text[..end];
    if end >= 7 && identifier(if decorated { unquote(word) } else { word }).is_some() {
        return None;
    }
    Some(&text[end..])
}

fn identifier(value: &str) -> Option<&'static str> {
    if matches!(value.len(), 7..=40 | 64)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
        && (value.len() >= 40 || value.bytes().any(|b| b.is_ascii_alphabetic()))
    {
        return Some("Hash");
    }
    if value.len() == 36 && uuid::Uuid::try_parse(value).is_ok() {
        return Some("UUID");
    }
    None
}

fn classify(value: &str) -> Option<&'static str> {
    // Device namespaces are not UNC file shares.
    if value.starts_with(r"\\.\") || value.starts_with(r"\\?\") {
        return None;
    }
    // Only the bounded URI parser above can admit an artifact. A broken
    // wrapper or invalid escape must never fall back to a shorter token.
    if value.starts_with(crate::artifact_uri::PREFIX) {
        return None;
    }
    if let Some((scheme, rest)) = value.split_once("://") {
        let file = scheme.eq_ignore_ascii_case("file");
        return (!rest.is_empty()
            && !value.contains(' ')
            && (file || (!rest.starts_with('/') && network_scheme(scheme))))
        .then_some("URL");
    }
    if let Some(kind) = identifier(value) {
        return Some(kind);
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
    // Markdown source links often omit the directory for sibling files.
    // Keep the complete line anchor, without treating a bare #L42 as a path.
    if let Some((name, range)) = value.split_once("#L") {
        if std::path::Path::new(name)
            .extension()
            .is_some_and(|ext| !ext.is_empty())
            && !name.contains([':', '=', '#'])
            && name.parse::<IpAddr>().is_err()
            && PositionRange::parse(range, "-L").is_some()
        {
            return Some("Path");
        }
    }
    let base = value
        .rsplit_once(':')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()));
    if base.is_some_and(|(path, _)| path.parse::<IpAddr>().is_ok()) {
        // An invalid port on an IP cannot be a source file line number.
        return None;
    }
    if base.is_some_and(|(path, _)| path.contains('.') && !path.starts_with(':'))
        || path_tail(value).is_some_and(|name| !name.is_empty())
        || windows_path(value)
        // A relative Windows path lacks both a drive root and a slash.
        // Require a valid range before admitting this extra spelling.
        || value.rsplit_once('\\').is_some_and(|(dir, leaf)| {
            !dir.is_empty()
                && !dir.contains('=')
                && !value.starts_with(r"\\")
                && local_line_range(value, leaf).is_some()
        })
    {
        return Some("Path");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlong_filters_never_copy_a_valid_prefix_of_the_query() {
        let mut picker = QuickSelect::new();
        picker.scan("https://private.example/ ./local.rs");
        for id in 0..MAX_ITEMS {
            picker.scan(&format!("https://example.org/{id}"));
        }
        assert_eq!(picker.len(), MAX_ITEMS);
        let prefix = format!("{:width$}", "type:url", width = MAX_FILTER_CHARS);
        for input in [
            format!("{prefix}-host:private.example"),
            format!("{prefix}-scheme:https"),
            format!("{prefix}-"),
            " ".repeat(MAX_FILTER_CHARS + 1),
            "界".repeat(MAX_FILTER_CHARS + 1),
        ] {
            picker.filter(&input);
            assert_eq!(picker.status(), "Filter too long · Limited snapshot");
            assert!(picker.filter_hint().unwrap().contains("2,048"));
            assert_eq!(picker.len(), 0);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_hosts(), None);
            assert_eq!(picker.copy_paths(), None);
            assert_eq!(picker.copy_dirs(), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_all(), None);
        }
        // GtkEntry counts Unicode scalars, not UTF-8 bytes. A corrected
        // filter exactly at the limit must work on the same snapshot.
        let exclude = "-host:private.example";
        picker.filter(&format!(
            "{}{exclude}",
            "\u{3000}".repeat(MAX_FILTER_CHARS - exclude.len())
        ));
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.len(), MAX_ITEMS - 1);
        assert_eq!(picker.copy_hosts().as_deref(), Some("example.org"));
        assert_eq!(picker.copy_paths().as_deref(), Some("./local.rs"));
        assert!(!picker.copy_all().unwrap().contains("private.example"));
    }

    #[test]
    fn source_filters_distinguish_older_output_and_keep_the_displayed_duplicate() {
        let mut picker = QuickSelect::new();
        picker.scan("./now.rs:42 ./shared.rs:42");
        picker.scan_archive(
            "./shared.rs:42 ./old.rs:42 https://example.test/a",
            std::iter::empty(),
        );
        picker.scan_archive("./old.rs:42 ./other.txt", std::iter::empty());
        let visible = "./now.rs:42\n./shared.rs:42";
        let older = "./old.rs:42\nhttps://example.test/a\n./other.txt";
        let all = format!("{visible}\n{older}");
        for query in [
            "source:grid",
            "SOURCE:SCREEN",
            "来源：屏幕",
            "来源:网格",
            "-source:history",
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(visible), "{query}");
            assert_eq!(picker.copy_row(2), None);
        }
        for query in [
            "来源：历史",
            "source:history",
            "-来源:屏幕",
            "source:grid、history -source:grid",
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(older), "{query}");
            assert_eq!(picker.copy_row(1), None);
            let (_, item) = picker.results().next().unwrap();
            assert_eq!(item.hint(0), "Alt+1  ·  Path  ·  History");
            assert_eq!(item.hint(9), "Path  ·  History");
        }
        picker.filter("来源：历史，屏幕");
        assert_eq!(picker.copy_all().as_deref(), Some(all.as_str()));
        picker.filter("source:history type:path line:42");
        assert_eq!(picker.copy_json().as_deref(), Some(r#"["./old.rs:42"]"#));
        picker.filter("source:grid source:history");
        assert_eq!(picker.len(), 0);
        assert!(picker.filter_error().is_none());
    }

    #[test]
    fn source_filter_never_expands_a_snapshot_or_revives_concealed_output() {
        let mut picker = QuickSelect::new();
        picker.scan("./visible");
        picker.scan_archive("./hidden ./other", std::iter::once(2..7));
        picker.filter("source:history");
        assert_eq!(picker.copy_at(0), None);
        picker.filter("source:grid");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./visible"));
        for query in [
            "source:",
            "-source:history,",
            "来源：空",
            "source:grid -来源：屏幕、未知",
            "source:grid source:history -source:xx",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid source"), "{query}");
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_json(), None);
        }
        picker.filter("type:path -source:history");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./visible"));
        picker.filter(r#""source:grid""#);
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.len(), 0);
    }

    #[test]
    fn unavailable_snapshot_never_enables_copy_after_a_query_edit() {
        let mut picker = QuickSelect::unavailable();
        for query in ["", "line:1", "line:", "/tmp"] {
            picker.filter(query);
            assert_eq!(picker.status(), "Snapshot unavailable");
            assert!(picker.filter_hint().unwrap().contains("F5"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
        }
    }

    #[test]
    fn line_filters_overlap_real_source_spans_and_copy_exact_values() {
        let values = [
            "src/İtem.RS:12:4",
            "README.md#L7-L12",
            "Program.cs(8,3)",
            r"C:\My Files\主程序.cs(21)",
            "https://host:12/src/Main.rs?x=3#L20-L30",
            "sandbox:/mnt/data/table.csv#L5",
            "127.0.0.1:12",
            "./test.rs",
            "./src/main.rs:0007",
            "./last.rs:4294967295:1",
            "./line:word",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(r#"src/İtem.RS:12:4 README.md#L7-L12 Program.cs(8,3): error "C:\My Files\主程序.cs(21)" https://host:12/src/Main.rs?x=3#L20-L30 sandbox:/mnt/data/table.csv#L5 127.0.0.1:12 ./test.rs ./src/main.rs:0007 ./last.rs:4294967295:1 ./line:word"#);
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, indices) in [
            ("LiNe:12", &[0, 1][..]),
            ("行号：8", &[1, 2]),
            ("line:4-7,21 -类型：网址", &[1, 3, 5, 8]),
            ("行号：5、8-12，30 -line:10", &[0, 2, 4, 5]),
            ("line:20-25 line:28-31 ext:rs", &[4]),
            ("line:12 name:i\u{307}tem.rs", &[0]),
            ("type:path name:*.rs -行号：7-12", &[7, 9]),
            ("-line:1-4294967295", &[6, 7, 10]),
            ("line:4294967295", &[9]),
            ("line:007 ext:RS", &[8]),
            ("「line:word」", &[10]),
            ("line:3", &[]), // A column, port or query parameter is not a line.
            ("line:4", &[]),
            ("line:12 -line:12", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = indices.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_all(),
                (!hits.is_empty()).then(|| hits.join("\n")),
                "{query}"
            );
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn local_line_ranges_filter_by_overlap_and_copy_originals_or_stripped_paths() {
        let mut picker = QuickSelect::new();
        let values = [
            "/src/İtem-3.RS:12-16",
            "/src/İtem-3.RS:14:2",
            "./lib.rs:0016-0020",
            "src/lib.rs:16-16",
            "项目 甲/源文件.rs:9-13",
            r"C:\My Files\Main.cs:10-20",
            r"\\host\share\lib.cpp:1-12",
            r"src\main.cs:16-24",
            "./Makefile:1-4294967295",
            "src/lib.rs:13-17",
        ];
        picker.scan(&values[..4].join(" "));
        picker.scan(&format!(r#""{}" "{}""#, values[4], values[5]));
        picker.scan(&values[6..9].join(" "));
        picker.scan_archive(values[9], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("line:16 ext:rs", &[0, 2, 3, 9][..]),
            ("行号：1-12，21-30 -line:13-17", &[6]),
            ("line:13 line:15 name:lib.rs", &[9]),
            ("line:13 line:15 -line:16 ext:rs", &[]),
            ("path:/src/İtem-3.rs line:14", &[0, 1]),
            ("path:* line:14 col:2", &[1]),
            ("dir:src line:12-16 -col:1-99", &[0, 3, 7, 9]),
            ("路径：「项目 甲/*」 行号：13-15", &[4]),
            (r"path:c:\* ext:cs line:20", &[5]),
            ("端口：12-16", &[]),
            ("line:4294967295", &[8]),
            ("source:history line:17", &[9]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&id| values[id]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
        picker.filter("line:14-16 ext:rs");
        assert_eq!(picker.copy_at(0).as_deref(), Some(values[0]));
        assert_eq!(
            picker.copy_paths().as_deref(),
            Some("/src/İtem-3.RS\n./lib.rs\nsrc/lib.rs")
        );
        assert_eq!(picker.copy_dirs().as_deref(), Some("/src\n.\nsrc"));
    }

    #[test]
    fn malformed_line_ranges_and_hyphenated_filenames_stay_literal() {
        for value in [
            "./x.rs:0-2",
            "./x.rs:3-2",
            "./x.rs:3-",
            "./x.rs:-4",
            "./x.rs:+1-2",
            "./x.rs:1-+2",
            "./x.rs:１-２",
            "./x.rs:1-4294967296",
            "./x.rs:1-2-3",
            "./x.rs:1-2:3",
            "./x.rs:1:2-3",
            "./x.rs#L1:2-3",
            "./x.rs:2-4#L8",
            "./x.rs:2-4#L8-L9",
            "./x.rs(1,2):3-4",
            "./x.rs?query:3-4",
            "./x.rs-1-2",
            "./x-1-2.rs",
            "./release-2026-10-27",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(value);
            assert_eq!(picker.copy_paths().as_deref(), Some(value), "{value}");
            picker.filter("line:1-4294967295");
            assert_eq!(picker.copy_all(), None, "{value}");
        }
    }

    #[test]
    fn ranges_require_a_local_file_not_a_host_url_or_directory() {
        let mut picker = QuickSelect::new();
        for value in [
            "example.org:12-16",
            "127.0.0.1:12-16",
            "[::1]:12-16",
            "localhost:12-16",
            "https://example.org:12-16",
            "https://example.org/src/x.rs:12-16",
            "file:///src/x.rs:12-16",
            "sandbox:/mnt/data/x.rs:12-16",
            "host:/src/x.rs:12-16",
            "//user@site/src/x.rs:12-16",
            "//site:8080/src/x.rs:12-16",
            "./dir/:12-16",
            "./dir/.:12-16",
            "./dir/..:12-16",
        ] {
            picker.scan(value);
        }
        picker.scan_archive("./hidden.rs:12-16", std::iter::once(0..5));
        picker.scan("./example.org:12-16");
        picker.filter("行号：14");
        assert_eq!(picker.copy_all().as_deref(), Some("./example.org:12-16"));
        picker.filter("port:12-16");
        assert_eq!(picker.copy_all(), None);
    }

    #[test]
    fn column_filters_require_explicit_coordinates_and_preserve_spelling() {
        let mut picker = QuickSelect::new();
        let values = [
            "src/İtem.RS:8:003",
            "src/lib.rs:8:9",
            "src/main.rs:8",
            "Program.cs(8,3)",
            r"C:\My Files\主程序.cs(21)",
            r"\\host\share\app.cs(5,1)",
            "./last.rs:1:4294967295",
            "./col:word",
            "src/old.rs:4:6",
        ];
        picker.scan(r#"src/İtem.RS:8:003 src/lib.rs:8:9 src/main.rs:8 Program.cs(8,3): error "C:\My Files\主程序.cs(21)" \\host\share\app.cs(5,1) ./last.rs:1:4294967295 ./col:word"#);
        picker.scan_archive("src/old.rs:4:6:fn build() {}", std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("CoL:3", &[0, 3][..]),
            ("列号：2-8", &[0, 3, 8]),
            ("line:8 col:2,3-9 -col:5,9", &[0, 3]),
            ("dir:src col:3-9 -列号：6、7，9", &[0]),
            ("col:1-9 col:5-12 ext:rs", &[1, 8]),
            ("列号：1 name:*.cs", &[5]),
            ("col:4294967295", &[6]),
            ("col:06 source:history", &[8]),
            ("-col:1-4294967295", &[2, 4, 7]),
            ("「col:word」", &[7]),
            ("col:3 -列号：3", &[]),
            ("col:8", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn unrelated_numbers_and_malformed_positions_never_supply_a_column() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "./x.rs:3 ./x.rs:0:3 ./x.rs:3:0 ./x.rs:3:+3 ./x.rs:3:3:3 ./x.rs::3 ",
            "./x.rs:3:4294967296 ./x.rs:4294967296:3 ./x.rs#L3-L9 ./dir/:7:3 ",
            "./x.cs(3) ./x.cs(0,3) ./x.cs(3,0) ./x.cs(3,2,3) ./x.cs(3,4294967296) ",
            "127.0.0.1:3 [::1]:3 example.org:3 127.0.0.1:7:3 127.0.0.1:65536:3 ",
            "https://host:3/x.rs:7:3 https://host/x.cs(7,3) https://host/x.rs?col=3#L7 ",
            "sandbox:/mnt/data/file.rs:7:3#L8 README.md#L3",
        ));
        picker.scan("src/file.rs:5:127.0.0.1:3");
        picker.filter("col:1-4294967295");
        assert_eq!(picker.copy_all(), None);
        picker.filter("name:file.rs line:5 -col:3");
        assert_eq!(picker.copy_all().as_deref(), Some("src/file.rs:5"));
        picker.scan("./127.0.0.1:7:3");
        picker.filter("line:7 col:3");
        assert_eq!(picker.copy_all().as_deref(), Some("./127.0.0.1:7:3"));
    }

    #[test]
    fn invalid_column_filters_block_copy_until_corrected() {
        let mut picker = QuickSelect::new();
        picker.scan("src/main.rs:7:1 ./other.rs:8:2");
        for bad in [
            "col:",
            "-列号：",
            "col:7-",
            "col:8-7",
            "col:0",
            "col:+7",
            "-col:3,",
            "列号：2、、3",
            "col:7:2",
            "col:1-4294967296",
            "type:url type:path -col:bad",
        ] {
            picker.filter(bad);
            assert_eq!(picker.filter_error(), Some("Invalid column"), "{bad}");
            assert!(picker.filter_hint().unwrap().contains("col:"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("col:2");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_row(0), None);
        assert_eq!(picker.copy_at(0).as_deref(), Some("./other.rs:8:2"));
    }

    #[test]
    fn scheme_filters_match_only_the_outer_url_and_preserve_original_values() {
        let values = [
            "HTTPS://İ:user@EXAMPLE.org:443/src/Lib.rs?to=ssh://other#L7",
            "http://example.org:443/?next=https://example.org/",
            "ssh://git@dev.example.org:22/repo",
            "GiT+SsH://git@dev.example.org:22/repo",
            "ws://socket.example.org",
            "wss://[2001:db8::1]:443/",
            "FILE:///tmp/https.txt",
            "192.0.2.7:443",
            "[2001:db8::1]:443",
            "./scheme:https",
            "sandbox:/mnt/data/report.html",
            "https://example.org:443/archive",
            "ftp://archive/old",
            "sftp://archive/new",
            "git://dev.example.org/repo",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(&values[..11].join(" "));
        picker.scan_archive(&values[11..].join(" "), std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("ScHeMe:HTTPS,ssH", &[0, 2, 11][..]),
            ("协议：https、SSH，git+ssh -scheme:ssh", &[0, 3, 11]),
            ("scheme:ssh,https,HTTPS scheme:git,https", &[0, 11]),
            (
                "scheme:https,ssh host:example.org port:443 source:grid",
                &[0],
            ),
            ("scheme:git,ssh host:*.example.org", &[2, 14]),
            ("scheme:git+ssh 端口：22", &[3]),
            ("scheme:ws", &[4]),
            ("scheme:wss 主机：[2001:db8::1]", &[5]),
            ("-协议：http,https type:url port:443", &[5]),
            ("scheme:file ext:txt", &[6]),
            ("来源：历史 -scheme:git,https", &[12, 13]),
            ("scheme:ftp -scheme:sftp", &[12]),
            ("scheme:SFTP", &[13]),
            (
                "-scheme:https,http,ws,wss,ssh,git,git+ssh,ftp,sftp,file",
                &[7, 8, 9, 10],
            ),
            ("「scheme:https」", &[9]),
            ("scheme:https -协议：HTTPS", &[]),
            ("scheme:ssh scheme:https", &[]),
            ("type:address,path scheme:http,https,file", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
        picker.filter("scheme:https,ssh");
        assert_eq!(
            picker.copy_hosts().as_deref(),
            Some("example.org\ndev.example.org")
        );
        assert_eq!(picker.copy_row(0).as_deref(), Some(values[0]));
        assert_eq!(picker.copy_row(1), None);
        picker.filter("scheme:file");
        assert_eq!(picker.copy_all().as_deref(), Some(values[6]));
        assert_eq!(picker.copy_hosts(), None);
        assert_eq!(picker.copy_paths(), None);
    }

    #[test]
    fn invalid_scheme_lists_never_widen_a_copy_and_recover_on_edit() {
        let mut picker = QuickSelect::new();
        picker.scan("https://site/ ./file.rs 127.0.0.1:443");
        for query in [
            "scheme:",
            "-协议：",
            "scheme:https://",
            "scheme:*",
            "scheme:git+",
            "scheme:sandbox",
            "-scheme:https,unknown",
            "协议：https、，ssh",
            "scheme:,http",
            "-scheme:https,",
            "scheme:https, ssh",
            "scheme:「https」",
            "scheme:http scheme:https -scheme:bad",
            "type:url type:path -协议：file,mailto",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid scheme"), "{query}");
            assert!(picker.filter_hint().unwrap().contains("scheme:"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_hosts(), None);
            assert_eq!(picker.copy_paths(), None);
        }
        picker.filter("-scheme:https");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_paths().as_deref(), Some("./file.rs"));
        assert_eq!(picker.copy_hosts().as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn host_filters_preserve_original_values_and_match_the_whole_host() {
        let mut picker = QuickSelect::new();
        let values = [
            "https://EXAMPLE.org",
            "HTTPS://İ:Example.org@Api.Example.Org:00443/src/Main.rs?to=127.0.0.1#L7-L9",
            "ssh://git@deep.dev.example.org:22/repo",
            "https://example.org.evil/example.org?next=example.org",
            "wss://主机.例子:443",
            "localhost:3000",
            "192.0.2.7",
            "192.0.2.7:443",
            "2001:DB8::443",
            "[2001:db8::1]:443",
            "https://[2001:DB8::1]/",
            "./host:example.org",
            "https://api.example.org:8443/",
        ];
        picker.scan(&values[..12].join(" "));
        picker.scan_archive(values[12], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("HoSt:example.org", &[0][..]),
            ("主机：*.example.org", &[1, 2, 12]),
            (
                "host:*.example.org -主机：deep* port:443 dir:src line:8",
                &[1],
            ),
            ("host:api.* source:history", &[12]),
            ("host:*.org host:*.example.org -host:api.*", &[2]),
            ("host:「*.例子」", &[4]),
            ("host:LOCALHOST", &[5]),
            ("host:192.0.2.7", &[6, 7]),
            ("host:192.0.2.* type:address port:443", &[7]),
            ("host:2001:db8::1", &[9, 10]),
            ("host:[2001:DB8::1] 类型：网址", &[10]),
            ("host:2001:db8::* -port:443", &[8, 10]),
            ("-host:*", &[11]),
            ("「host:example.org」", &[11]),
            ("host:example.org port:443", &[]),
            ("host:127.0.0.1", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn split_userinfo_never_becomes_a_host_or_a_separate_copy_target() {
        for input in [
            "https://privateToken:'pass'@example.org/x",
            "https://privateToken，x@example.org/",
            "https://privateToken:'192.0.2.3'@example.org/x",
            "SSH://privateToken:\"two words\"@example.org/x",
            "'https://privateToken'@example.org/x",
            "“https://privateToken，pass@example.org/x”",
            "URL=https://privateToken：192.0.2.3，pass@example.org/x",
            "git+ssh://privateToken:22，pass@[::1]:443/repo",
            "//privateToken，pass@example.org/work/file.rs",
            "//privateToken:'pass'@example.org/work/file.rs",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(&format!("{input}，https://safe.test/ ./ok"));
            assert_eq!(
                picker.copy_all().as_deref(),
                Some("https://safe.test/\n./ok"),
                "{input}"
            );
            assert_eq!(picker.copy_hosts().as_deref(), Some("safe.test"), "{input}");
            assert_eq!(picker.copy_paths().as_deref(), Some("./ok"), "{input}");
            assert_eq!(picker.copy_dirs().as_deref(), Some("."), "{input}");
            for query in [
                "host:privatetoken",
                "host:192.0.2.3",
                "port:22",
                "-host:safe.test type:url",
            ] {
                picker.filter(query);
                assert_eq!(picker.copy_all(), None, "{input} {query}");
                assert_eq!(picker.copy_hosts(), None, "{input} {query}");
            }
        }
    }

    #[test]
    fn complete_urls_and_independent_neighbors_keep_their_own_hosts() {
        let mut picker = QuickSelect::new();
        picker.scan(
            "\"https://user:'pass'@One.test/x\" [site](ssh://user，name@Two.test:22/repo) \
             https://three.test，https://user:p@four.test/ \
             https://five.test/path，me@host https://six.test?q=a，me@host \
             https://seven.test#x，me@host https://eight.test|me@host",
        );
        assert_eq!(picker.copy_hosts().as_deref(), Some(
            "one.test\ntwo.test\nthree.test\nfour.test\nfive.test\nsix.test\nseven.test\neight.test"
        ));
        picker.filter("host:one.test");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://user:'pass'@One.test/x")
        );
        picker.filter("host:two.test port:22");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("ssh://user，name@Two.test:22/repo")
        );
    }

    #[test]
    fn interrupted_authority_is_discarded_across_value_and_snapshot_limits() {
        for size in [MAX_VALUE, MAX_BYTES] {
            let mut picker = QuickSelect::new();
            picker.scan(&format!(
                "https://privateToken，{}@example.org/path\n./ok",
                "，".repeat(size)
            ));
            assert!(picker.limited);
            assert_eq!(picker.copy_all().as_deref(), Some("./ok"));
            assert_eq!(picker.copy_hosts(), None);
        }
    }

    #[test]
    fn copy_hosts_strips_credentials_and_deduplicates_after_filtering() {
        let grid = [
            "https://İ:secret@Api.Example.ORG:443/a?target=hidden.example#private",
            "./src/app.rs:443",
            "[2001:DB8::1]:22",
            "wss://[2001:db8::1]:443/",
            "192.0.2.1:3000",
            "ssh://git@api.example.org:22/repo",
            "https://user:p%40ss@主机.例子:443",
            "localhost:8080",
        ];
        let history = [
            "https://例子.测试?password=secret",
            "http://API.EXAMPLE.ORG/",
            "192.0.2.1",
            "2001:db8::1",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(&grid.join(" "));
        picker.scan_archive(&history.join(" "), std::iter::empty());
        let all = "api.example.org\n2001:db8::1\n192.0.2.1\n主机.例子\nlocalhost\n例子.测试";
        for (query, expected) in [
            ("", Some(all)),
            ("host:*", Some(all)),
            (
                "source:history",
                Some("例子.测试\napi.example.org\n192.0.2.1\n2001:db8::1"),
            ),
            (
                "type:url port:443 -host:*.例子",
                Some("api.example.org\n2001:db8::1"),
            ),
            ("port:22", Some("2001:db8::1\napi.example.org")),
            ("主机：[2001:DB8::1]", Some("2001:db8::1")),
            ("type:path", None),
            ("host:missing.example", None),
            ("-host:*", None),
            ("-host:bad:443", None),
            ("port:443,", None),
        ] {
            picker.filter(query);
            assert_eq!(picker.has_hosts(), expected.is_some(), "{query}");
            assert_eq!(picker.copy_hosts().as_deref(), expected, "{query}");
        }
        picker.filter("");
        assert_eq!(picker.copy_at(0).as_deref(), Some(grid[0]));
        assert_eq!(picker.copy_paths().as_deref(), Some("./src/app.rs"));
        let mut unavailable = QuickSelect::unavailable();
        unavailable.filter("host:*");
        assert!(!unavailable.has_hosts());
        assert_eq!(unavailable.copy_hosts(), None);
    }

    #[test]
    fn hosts_ignore_local_files_and_malformed_authorities() {
        let mut picker = QuickSelect::new();
        let values = [
            "example.org:443",
            "src/example.org:9:3",
            r"\\example.org\share\a",
            "//example.org/share/a",
            "FILE://example.org/share/a",
            "sandbox:/mnt/data/example.org#L7",
            "https://[bad]:443/",
            "https://user@a@example.org:443",
            "https://user@:443",
            "https://example.org:65536/",
            "https://example.org:bad/",
            "https://2001:db8::1/",
            r"https://example.org\path:443/",
        ];
        picker.scan(&values.join(" "));
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        assert!(!picker.has_hosts());
        assert_eq!(picker.copy_hosts(), None);
        picker.filter("host:*");
        assert_eq!(picker.copy_all(), None);
        picker.filter("-主机：*");
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
    }

    #[test]
    fn invalid_host_patterns_disable_copy_including_exclusions() {
        let mut picker = QuickSelect::new();
        picker.scan("./notes.md ::1 https://[::1]:443/");
        for query in [
            "host:",
            "-主机：",
            "host:https://example.org",
            "-host:example.org:443",
            "host:[::1]:443",
            "host:user@example.org",
            "host:*.example.org,foo",
            "host:bad?name",
            "host:[broken]",
            "host:*:443",
            "host:foo..bar",
            "host:「two words」",
            "type:url type:path -host:/",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid host"), "{query}");
            assert!(picker.filter_hint().unwrap().contains("host:"));
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_row(1), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_paths(), None);
        }
        for query in ["host:::1", "主机：[::1]"] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None);
            assert_eq!(
                picker.copy_all().as_deref(),
                Some("::1\nhttps://[::1]:443/")
            );
        }
    }

    #[test]
    fn port_filters_preserve_explicit_endpoints_and_combine_with_other_fields() {
        let mut picker = QuickSelect::new();
        let values = [
            "127.0.0.1:1",
            "localhost:3000",
            "[::1]:3100",
            "HTTPS://me:3000@Host:00443/src/İ.rs?via=127.0.0.1:1#L7-L9",
            "wss://[2001:db8::443]:3001?x=:3100",
            "ssh://主机:65535",
            "https://host/",
            "./port:443",
            "git+ssh://git@server:22/Repo.git",
            "192.0.2.7:443",
        ];
        picker.scan(&values[..8].join(" "));
        picker.scan_archive(&values[8..].join(" "), std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("PoRt:443", &[3, 9][..]),
            ("端口：3000-3100", &[1, 2, 4]),
            ("port:443,3000-3100 -端口：3001", &[1, 2, 3, 9]),
            ("端口：65535、1，22", &[0, 5, 8]),
            ("port:1-3001 port:3000-3100", &[1, 4]),
            ("来源：历史 port:22,443 类型：地址", &[9]),
            ("ext:rs line:8 dir:src port:0443", &[3]),
            ("type:url port:3001", &[4]),
            ("-port:1-65535", &[6, 7]),
            ("「port:443」", &[7]),
            ("port:443 -port:443", &[]),
            ("port:3100 type:url", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&i| values[i]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn ports_ignore_implicit_or_malformed_endpoints_and_unrelated_numbers() {
        for value in [
            "192.0.2.7",
            "2001:db8::443",
            "::1",
            "localhost:0",
            "127.0.0.1:0",
            "[::1]:0",
            "https://host/",
            "http://host:0/",
            "https://host:65536/",
            "https://host:+443/",
            "https://host:-443/",
            "https://host:４４３/",
            "https://host:443x/",
            "https://host:8:443/",
            "https://:443/",
            "https://[::443]/",
            "https://2001:db8::443/",
            "https://[bad]:443/",
            "https://[::1]:65536/",
            "https://me:443@host",
            "https://a@b@host:443",
            "https://host/src/main.rs:443",
            "https://host?next=localhost:443",
            "https://host#redirect:443",
            r"https://host\path:443/",
            "file://server:443/src",
            "src/main.rs:443:22",
            "app.rs:443",
            "./127.0.0.1:443",
            "sandbox:/mnt/data/notes.txt#L443",
            r"C:\code\app.cs(443,22)",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(value);
            assert_eq!(picker.copy_at(0).as_deref(), Some(value));
            picker.filter("port:1-65535");
            assert_eq!(picker.copy_all(), None, "{value}");
        }
        let mut picker = QuickSelect::new();
        picker.scan("net/config.ini:443:192.0.2.7:8080");
        picker.filter("port:443");
        assert_eq!(picker.copy_all(), None);
        picker.filter("port:8080");
        assert_eq!(picker.copy_all().as_deref(), Some("192.0.2.7:8080"));
    }

    #[test]
    fn invalid_port_ranges_block_all_copy_routes_including_exclusions() {
        let mut picker = QuickSelect::new();
        picker.scan("./notes.md localhost:443");
        for query in [
            "port:",
            "-端口：",
            "port:0",
            "port:+1",
            "port:-1",
            "port:８０",
            "port:65536",
            "port:0-22",
            "port:443-",
            "port:443-80",
            "-port:443,1-65536",
            "-port:1-2-3",
            "port:443,",
            "端口：22、、443",
            "type:path type:url -port:bad",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid port"), "{query}");
            assert!(picker.filter_hint().unwrap().contains("65535"));
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_row(1), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_paths(), None);
        }
        picker.filter("port:443");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_all().as_deref(), Some("localhost:443"));
    }

    #[test]
    fn invalid_line_filters_block_every_copy_route_and_recover() {
        let mut picker = QuickSelect::new();
        picker.scan("./main.rs:7 ./other.rs:8");
        for bad in [
            "line:",
            "-行号：",
            "line:-5",
            "line:7-",
            "line:8-7",
            "line:0",
            "line:1-0",
            "line:+7",
            "line:1-+7",
            "-line:7,",
            "行号：7、、8",
            "-line:7-8-9",
            "line:7:2",
            "line:4294967296",
            "line:1-4294967296",
            "line:７",
            "type:url type:path -line:bad",
        ] {
            picker.filter(bad);
            assert_eq!(picker.filter_error(), Some("Invalid line"), "{bad}");
            assert!(picker.filter_hint().unwrap().contains("line:"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("line:8");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_row(0), None);
        assert_eq!(picker.copy_at(0).as_deref(), Some("./other.rs:8"));
    }

    #[test]
    fn malformed_locations_and_unrelated_url_numbers_do_not_supply_lines() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "./x.rs:0 ./x.rs:4:0 ./x.rs:0:5 ./x.rs:4:5:6 ./x.rs::5 ./x.rs:+4:5 ",
            "./x.rs:4294967296:5 ./x.rs:4:4294967296 ./x.rs#L0 ./x.rs#L7-L5 ",
            "./x.rs#L4294967296 ./x.rs#L8-L9-L10 ./x.rs#file:7 ./dir/:7 ",
            "./x.cs(0,7) ./x.cs(7,0) ./x.cs(1,2,3) https://host:7 https://host#L7 ",
            "https://host/?x=other.rs#L7 https://host/src.rs:7 https://host/a#page=7 ",
            "https://host/a?line=7 https://host/a#L1-L5?x=7 https://host/a#ref#L7 ",
            "sandbox:/mnt/data/table.csv#page=7 ./ok.rs:7:1",
        ));
        picker.filter("line:1-4294967295");
        assert_eq!(picker.copy_all().as_deref(), Some("./ok.rs:7:1"));
        picker.filter("name:x.rs ext:rs");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./x.rs:0\n./x.rs:4:0\n./x.rs:0:5\n./x.rs:4294967296:5\n./x.rs:4:4294967296")
        );
    }

    #[test]
    fn plain_log_words_preserve_identifiers_and_the_snapshot_limit() {
        let hash = "1".repeat(40);
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let text = format!(
            "build_tag warning -n 01234567 (abcdef0),\t{{{uuid}}} {hash}; abcdef0 ./ok {}",
            "x".repeat(MAX_VALUE + 1)
        );
        let mut picker = QuickSelect::new();
        picker.scan(&text);
        assert_eq!(
            picker.copy_all(),
            Some(format!("abcdef0\n{uuid}\n{hash}\n./ok"))
        );
        assert!(picker.limited);
    }

    #[test]
    fn ambiguous_coordinates_and_invalid_addresses_never_imply_a_column() {
        for token in [
            "src/log.ini:8:2001:db8::1",
            "src/log.ini:8:1:2:3:4:5:6:7:8",
            "src/log.ini:8:127.0.0.1:65536",
            "src/log.ini:8:0:127.0.0.1",
            "src/log.ini:8:3:127.0.0.256",
            "src/log.ini:8:3:1:2",
            "src/log.ini:8:1234567890123456789012345678901234567890",
        ] {
            assert_eq!(grep_location(token), None, "{token}");
        }
    }

    #[test]
    fn grep_lines_keep_the_location_and_scan_the_result_separately() {
        let cases = [
            (
                "src/库/reader_test.rs:25:let path = \"./a\";",
                "src/库/reader_test.rs:25\n./a",
            ),
            ("  ./src/lib.rs:32:9:fn helper() {}", "./src/lib.rs:32:9"),
            (
                "./src/lib.rs:41:https://example.test/x",
                "./src/lib.rs:41\nhttps://example.test/x",
            ),
            ("src/读取.rs:6:提示：完成", "src/读取.rs:6"),
            ("src/log.ini:8:127.0.0.1", "src/log.ini:8\n127.0.0.1"),
            (
                "src/log.ini:8:127.0.0.1:8000",
                "src/log.ini:8\n127.0.0.1:8000",
            ),
            (
                "src/log.ini:8:3:127.0.0.1:80",
                "src/log.ini:8:3\n127.0.0.1:80",
            ),
            (
                "src/list.txt:9:4:16fd2706-8baf-433b-82eb-8c7fada847da",
                "src/list.txt:9:4\n16fd2706-8baf-433b-82eb-8c7fada847da",
            ),
            (r"C:\src\mod.cpp:18:4:error: failed", r"C:\src\mod.cpp:18:4"),
            (
                "src/test.ts:14:./docs/ref.md#L1",
                "src/test.ts:14\n./docs/ref.md#L1",
            ),
        ];
        for (row, expected) in cases {
            let mut picker = QuickSelect::new();
            picker.scan(row);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{row}");
            picker.filter("line:5-41 type:path");
            assert_eq!(
                picker.copy_all().as_deref(),
                expected.lines().next(),
                "{row}"
            );
        }
    }

    #[test]
    fn grep_never_salvages_part_of_a_token_with_invisible_bytes() {
        for row in [
            "src/x.rs:7:5:\u{fffd}",
            "src/x.rs:7:5:./other\0.txt",
            "src/\u{202e}x.rs:7:./other",
            "\0src/x.rs:7:./other",
            "src/x.rs:7:\u{200b}hidden",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(row);
            assert_eq!(picker.copy_all(), None, "{row:?}");
        }
    }

    #[test]
    fn grep_locations_never_repair_malformed_coordinates_or_split_literal_names() {
        for row in [
            "src/x.rs:0:fn",
            "src/x.rs:1:0:fn",
            "src/x.rs:1:2:3",
            "src/x.rs:1:2:3:fn",
            "src/x.rs:+7:fn",
            "src/x.rs:7:-3:fn",
            "src/x.rs:7:4294967296:fn",
            "src/x.rs:4294967296:fn",
            "src/x.rs::7:fn",
            "src/x.rs:7::name",
            "https://example.test/src/x.rs:7:fn",
            "https://example.test:7:fn",
            "127.0.0.1:8080:fn",
            "[::1]:8080:fn",
            "example.test:8080:fn",
            r"\\.\pipe\bad.cs:7:alert",
            r"\\?\UNC\srv\share\bad.cs:7:alert",
            "2026-12-26T14:07:22",
            "src/a.rs?x=5:7:fn",
            "other ./one.rs:5:value",
            "'./one.rs:5:value'",
            "「./one.rs:5:value」",
            "[x](./one.rs:5:value)",
        ] {
            let mut picker = QuickSelect::new();
            picker.scan(row);
            picker.filter("line:1-4294967295");
            assert_eq!(picker.copy_all(), None, "{row}");
        }
    }

    #[test]
    fn windows_diagnostics_keep_spaces_without_swallowing_neighbours() {
        let cases = [
            (
                r"12>C:\Program Files\src\foo.cs(3): error",
                r"C:\Program Files\src\foo.cs(3)",
            ),
            (
                r"C:\one.cs(1) Program.cs(8,3): error",
                "C:\\one.cs(1)\nProgram.cs(8,3)",
            ),
            (
                r"C:\file.txt src/next.rs(3): error",
                "C:\\file.txt\nsrc/next.rs(3)",
            ),
            (
                r"\\.\pipe\bad.cs:3 \\?\UNC/srv/share/bad.cs(7) ./ok",
                "./ok",
            ),
            (
                r"C:/Program Files/src/Foo.cs(12,7): error",
                "C:/Program Files/src/Foo.cs(12,7)",
            ),
            (
                r"  \\server\share\My Project\主程序.cs(8,3) : error",
                r"\\server\share\My Project\主程序.cs(8,3)",
            ),
            (
                r"C:\Program Files (x86)\App\main.cpp(42)：错误",
                r"C:\Program Files (x86)\App\main.cpp(42)",
            ),
            (
                r#" "src\My Lib.cs(3,1)" "Program.cs(8,3)": error"#,
                "src\\My Lib.cs(3,1)\nProgram.cs(8,3)",
            ),
            (
                r"\\server\share\ ./next C:\dir\ ./end",
                "\\\\server\\share\\\n./next\nC:\\dir\\\n./end",
            ),
            (
                r"C:\other ./src/next.rs(3): error",
                "C:\\other\n./src/next.rs(3)",
            ),
            (
                r"\\.\pipe\bad.cs(7) \\?\UNC\srv\share\bad.cs(7) ./ok",
                "./ok",
            ),
        ];
        for (text, expected) in cases {
            let mut picker = QuickSelect::new();
            picker.scan(text);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn compiler_locations_preserve_coordinates_and_require_a_valid_suffix() {
        let text = concat!(
            r"Program.cs(8,3): error index.ts(5,6) : note 主程序.cs(23)：错误 ",
            r"src\Lib.cs(3,1) C:/src/Main.cpp(42) 「C:/项目 甲/源.cpp(12,7)」 ",
            r"\\server\share\readme.txt console.log(1) Math.min(1,2) 192.0.2.1(8): ",
            r"bad.cs(0): bad.cs(1,0): bad.cs(+1): bad.cs(2,): bad.cs(1,2,3): ",
            r"bad.cs(4294967296): report(2026): .cs(7): c://invalid ",
            r"./x.cs(0) ./x.cs(2,3,4) ./x.cs(backup) https://host/x.cs(7) ./src/值.cs(4294967295,9)",
        );
        let expected = [
            "Program.cs(8,3)",
            "index.ts(5,6)",
            "主程序.cs(23)",
            r"src\Lib.cs(3,1)",
            "C:/src/Main.cpp(42)",
            "C:/项目 甲/源.cpp(12,7)",
            r"\\server\share\readme.txt",
            "./x.cs(0)",
            "./x.cs(2,3,4)",
            "./x.cs(backup)",
            "https://host/x.cs(7)",
            "./src/值.cs(4294967295,9)",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(text);
        assert_eq!(picker.copy_all(), Some(expected.join("\n")));
        for (query, indices) in [
            ("name:main.cpp", &[4][..]),
            ("文件名：源.cpp", &[5]),
            ("ext:cs", &[0, 2, 3, 11]),
            ("后缀：cpp，ts", &[1, 4, 5]),
            ("name:x.cs(*)", &[7, 8, 9, 10]),
        ] {
            picker.filter(query);
            let values: Vec<_> = indices.iter().map(|&i| expected[i]).collect();
            assert_eq!(
                picker.copy_json(),
                Some(serde_json::to_string(&values).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn paired_cjk_quotes_keep_path_spaces_and_do_not_join_neighbors() {
        let text = concat!(
            r#"报告：“./本月 报告（终稿）.pdf”「src/示例 1.rs:9」『C:\My Files\图.png』，./next "#,
            r#"「C:\」 “C:\My Files\” ./later “2026/12/26 ./note” “说明 ./normal” "#,
            r#"“"./A B" ./last” “./坏� /tmp/leak” “./open suffix"#,
        );
        let expected = [
            "./本月 报告（终稿）.pdf",
            "src/示例 1.rs:9",
            r"C:\My Files\图.png",
            "./next",
            r"C:\",
            r"C:\My Files\",
            "./later",
            "./note",
            "./normal",
            "./A B",
            "./last",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(text);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn copy_locations_normalizes_before_deduplication_without_changing_originals() {
        let mut picker = QuickSelect::new();
        picker.scan("src/App.cs(8,3) src/App.cs:008:003 src/App.cs#L7-L10 src/App.cs:7-10");
        picker.scan("src/App.cs(8) src/App.cs:8-8 src/app.cs:8 src/App.cs:9:3");
        picker.scan("README.md#L7-L10 ./README.md:7-10 Program.cs(7): error");
        picker.scan("Program.cs(7,2): error Program.cs:7:2 ./Program.cs:7");
        picker.scan_archive("src/App.cs:8:3 src/İtem.RS:10:1", std::iter::empty());
        let originals = picker.copy_json();
        let paths = picker.copy_paths();
        assert!(picker.has_locations());
        assert_eq!(
            picker.copy_locations().unwrap(),
            [
                "src/App.cs:8:3",
                "src/App.cs:7-10",
                "src/App.cs:8",
                "src/app.cs:8",
                "src/App.cs:9:3",
                "./README.md:7-10",
                "./Program.cs:7",
                "Program.cs:7:2",
                "src/İtem.RS:10:1"
            ]
            .join("\n")
        );
        assert_eq!(picker.copy_json(), originals);
        assert_eq!(picker.copy_paths(), paths);
        picker.filter("line:9 -col:3");
        assert_eq!(
            picker.copy_locations().as_deref(),
            Some("src/App.cs:7-10\n./README.md:7-10")
        );
        picker.filter("source:history col:1,3");
        assert_eq!(
            picker.copy_locations().as_deref(),
            Some("src/App.cs:8:3\nsrc/İtem.RS:10:1")
        );
        picker.filter("path:src/* 行号：8 列号：3");
        assert_eq!(picker.copy_locations().as_deref(), Some("src/App.cs:8:3"));
    }

    #[test]
    fn copy_locations_quotes_whole_literals_and_preserves_drive_and_share_paths() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"“./我的 项目/İtem.RS#L7-L9” "./我的 项目/İtem.RS:7-9""#);
        picker.scan(r#""./O'Brien.rs:3" './a "note".rs:2:1' "./a[b].rs:5""#);
        picker.scan(r"C:\My Files\Main.cs(08,3): error");
        picker.scan(r"\\host\share\app.cs(2) c:/src/lib.rs:9-20");
        assert_eq!(
            picker.copy_locations().unwrap(),
            [
                r#""./我的 项目/İtem.RS:7-9""#,
                r#""./O'Brien.rs:3""#,
                r#"'./a "note".rs:2:1'"#,
                r#""./a[b].rs:5""#,
                r#""C:\My Files\Main.cs:8:3""#,
                r"\\host\share\app.cs:2",
                "c:/src/lib.rs:9-20",
            ]
            .join("\n")
        );
    }

    #[test]
    fn copy_locations_rejects_ambiguous_positions_and_invalidated_selections() {
        let mut picker = QuickSelect::new();
        for row in [
            "src/lib.rs app.rs:8 example.org:443 localhost:80 127.0.0.1:12:3",
            "https://site/app.rs#L7 file:///tmp/x.txt#L7 sandbox:/mnt/data/app.rs#L4",
            "host:/src/lib.rs:9 ssh:user@host/src/lib.rs:2 //site:8443/app.js#L2",
            "./x.rs:0 ./x.rs:3:0 ./x.rs#L9-L2 ./x.rs:4:5:6 ./x.rs:1-2:3",
            "./x.rs(7,2):3 ./x.rs:2#L8 ./x.rs(8)#L7 ./x.rs?view=1#L8",
            "./x.rs:2-4#L6 ./bad:folder/x.rs:2 ./folder/:2 ./folder/..:4",
            "./x\u{202e}y.rs:4 ./bad\u{fffd}.txt:4 ./zero\u{200b}.txt:4",
            r#"“./a 'b' "c".rs:7”"#,
        ] {
            picker.scan(row);
            assert_eq!(picker.copy_locations(), None, "{row}");
            assert!(!picker.has_locations());
        }
        picker.scan_archive("src/hidden.rs:8", std::iter::once(0..5));
        assert!(picker.has_paths() && !picker.has_locations());
        picker.scan("./app.rs:8");
        assert_eq!(picker.copy_locations().as_deref(), Some("./app.rs:8"));
        for query in ["type:url", "line:0", "col:1", "-dir:", "path:src/*"] {
            picker.filter(query);
            assert!(!picker.has_locations(), "{query}");
            assert_eq!(picker.copy_locations(), None, "{query}");
        }
        assert_eq!(QuickSelect::unavailable().copy_locations(), None);
    }

    #[test]
    fn copy_paths_strips_coordinates_then_deduplicates_exact_visible_spellings() {
        let mut picker = QuickSelect::new();
        picker.scan("src/İtem.RS:8:3:fn run() {}");
        picker.scan("https://site/src/Main.rs#L7 src/İtem.RS:2 ./主程序.rs#L7-L9 src/İtem.RS");
        picker.scan(r"C:\My Files\Main.cs(8,3): error");
        picker.scan(r#"“C:\My Files\Main.cs(9)” \\host\share\app.cs(2) Program.cs(3,2): error"#);
        picker.scan("README.md#L2 ./主程序.rs:3:1 ./Main.rs ./main.rs ./a%20b.rs");
        picker.scan_archive("src/İtem.RS:20 tests/other.rs:20:1", std::iter::empty());
        let originals = picker.copy_all().unwrap();
        let paths = [
            "src/İtem.RS",
            "./主程序.rs",
            r"C:\My Files\Main.cs",
            r"\\host\share\app.cs",
            "Program.cs",
            "README.md",
            "./Main.rs",
            "./main.rs",
            "./a%20b.rs",
            "tests/other.rs",
        ];
        assert!(picker.has_paths());
        assert_eq!(picker.copy_paths(), Some(paths.join("\n")));
        assert_eq!(picker.copy_all(), Some(originals));
        picker.filter("line:8 col:3");
        assert_eq!(picker.copy_paths(), Some([paths[0], paths[2]].join("\n")));
        assert_eq!(picker.copy_row(0).as_deref(), Some("src/İtem.RS:8:3"));
        picker.filter("source:history");
        assert_eq!(picker.copy_paths(), Some([paths[0], paths[9]].join("\n")));
        picker.filter("  ");
        assert_eq!(picker.copy_paths(), Some(paths.join("\n")));
    }

    #[test]
    fn copy_paths_skips_non_files_and_cannot_reuse_a_stale_target() {
        let mut picker = QuickSelect::new();
        for row in [
            "https://example.test/file.rs:8 file:///tmp/x.txt#L7 file:/tmp/x.txt:8",
            "host:/src/lib.rs:9 ssh:user@host/src/lib.rs:2",
            "sandbox:/mnt/data/file.rs#L4 127.0.0.1:80 [::1]:8 deadbeef",
            "127.0.0.1:7:3 550e8400-e29b-41d4-a716-446655440000",
            r"./dir/ ./dir/. ./dir/.. C:\temp\",
            "./x\u{202e}y.rs:4 ./bad\u{fffd}.txt ./zero\u{200b}.txt ./a\0b",
        ] {
            picker.scan(row);
        }
        picker.scan_archive("./hidden.rs:2", std::iter::once(2..5));
        assert!(picker.len() > 0);
        assert!(!picker.has_paths());
        assert_eq!(picker.copy_paths(), None);
        picker.scan("src/main.rs:8");
        assert_eq!(picker.copy_paths().as_deref(), Some("src/main.rs"));
        for query in ["type:url", "sandbox:", "col:1", "line:", "-dir:"] {
            picker.filter(query);
            assert!(!picker.has_paths(), "{query}");
            assert_eq!(picker.copy_paths(), None, "{query}");
        }
        assert_eq!(QuickSelect::unavailable().copy_paths(), None);
    }

    #[test]
    fn copy_dirs_keeps_explicit_parents_in_filtered_order() {
        let mut picker = QuickSelect::new();
        picker.scan(r#"“./İstanbul 项目/Main.RS:8:3” src/lib.rs#L7-L9 “./İstanbul 项目/test.rs”"#);
        picker.scan(r#"SRC/lib.rs:8:3 ./src/app.rs:1 ./two\ words.rs:2 ../foo.txt"#);
        picker.scan_archive("src/old.rs:8:3 tests/other.rs:8", std::iter::empty());
        let paths = picker.copy_paths();
        assert!(picker.has_dirs());
        assert_eq!(
            picker.copy_dirs().as_deref(),
            Some("./İstanbul 项目\nsrc\nSRC\n./src\n.\n..\ntests")
        );
        assert_eq!(picker.copy_paths(), paths);
        picker.filter("line:8 col:3");
        assert_eq!(
            picker.copy_dirs().as_deref(),
            Some("./İstanbul 项目\nSRC\nsrc")
        );
        picker.filter("来源：历史 -目录：tests");
        assert_eq!(picker.copy_dirs().as_deref(), Some("src"));
        picker.filter("source:grid 目录：“İstanbul 项目” ext:rs");
        assert_eq!(picker.copy_dirs().as_deref(), Some("./İstanbul 项目"));
    }

    #[test]
    fn copy_dirs_preserves_unix_drive_and_share_roots() {
        let mut picker = QuickSelect::new();
        picker.scan(r"/etc.txt:5 /a.rs#L3 C:\Main.cs(4,1) c:/app.c:8:3");
        picker.scan(r"C:\My Project\Main.cs(8,3): error");
        picker.scan(r"\\Host\Share\a.rs:2 \\Host\Share\b.rs //host/share/sub/file.rs:3");
        picker.scan(r"//host/share/app.txt:1 \\Host\Share //host/share");
        let expected = [
            "/",
            r"C:\",
            "c:/",
            r"C:\My Project",
            r"\\Host\Share",
            "//host/share/sub",
            "//host/share",
        ];
        assert_eq!(picker.copy_dirs(), Some(expected.join("\n")));
        picker.filter("line:8");
        assert_eq!(picker.copy_dirs().as_deref(), Some("c:/\nC:\\My Project"));
    }

    #[test]
    fn copy_dirs_skips_unknown_parents_and_discards_stale_targets() {
        let mut picker = QuickSelect::new();
        picker.scan(r"README.md#L1 Program.cs(4,3): error //host/share \\host\share");
        picker.scan("ssh://example.org/work/main.rs sandbox:/mnt/data/log.txt file:///tmp/a");
        picker.scan("host:/tmp/a ./dir/ ./dir/. ./dir/.. ./bad\u{202e}/a.rs");
        picker.scan_archive("hidden/a.rs:7", std::iter::once(0..3));
        assert!(picker.has_paths());
        assert!(!picker.has_dirs());
        assert_eq!(picker.copy_dirs(), None);
        picker.scan("src/visible.rs:10");
        assert_eq!(picker.copy_dirs().as_deref(), Some("src"));
        for query in [
            "type:url",
            "name:README.md",
            "line:1",
            "dir:",
            "line:10 -type:invalid",
        ] {
            picker.filter(query);
            assert!(!picker.has_dirs(), "{query}");
            assert_eq!(picker.copy_dirs(), None, "{query}");
        }
        assert_eq!(QuickSelect::unavailable().copy_dirs(), None);
    }

    #[test]
    fn copy_paths_distinguishes_protocol_relative_links_from_unc_locations() {
        let mut picker = QuickSelect::new();
        picker.scan("[js](//cdn.example.org:443/assets/app.js?ver=1#L3)");
        picker.scan("//cdn.example.org:8443/app.js //cdn.example.org/app.js?v=2");
        assert_eq!(picker.len(), 3);
        picker.scan(
            "//user:secret@site/folder/file.rs //user@site/folder/x.cs //site:bad/share/app.js",
        );
        assert!(!picker.has_paths());
        assert_eq!(picker.copy_paths(), None);
        assert_eq!(picker.copy_dirs(), None);
        picker.scan(r"//host/share //server.test/share/main.rs:8:3 \\host\share\app.cs(8,3)");
        assert_eq!(
            picker.copy_paths().as_deref(),
            Some("//host/share\n//server.test/share/main.rs\n\\\\host\\share\\app.cs")
        );
    }

    #[test]
    fn copy_paths_keeps_unrecognized_suffixes_and_literal_punctuation() {
        let mut picker = QuickSelect::new();
        let paths = [
            "./x.rs:7:0",
            "./x.rs:4:5:6",
            "./x.rs#L9-L2",
            "./foo.cs(backup)",
            "./foo.cs(0,2)",
            "./report 'final' 计划.pdf",
            "./data/a;b.txt",
        ];
        for path in paths {
            picker.scan(&format!("“{path}”"));
        }
        assert_eq!(picker.copy_paths(), Some(paths.join("\n")));
    }

    #[test]
    fn json_copy_exports_only_filtered_originals_in_display_order() {
        let mut picker = QuickSelect::new();
        assert!(picker.copy_json().is_none());
        picker.scan(
            r#"“C:\My Files\工具.RS” ./lib.rs:12:4 https://site/x.rs?v=1 ./lib.rs:12:4 127.0.0.1"#,
        );
        picker.filter("类型：路径 文件名：*.rs");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["C:\\My Files\\工具.RS","./lib.rs:12:4"]"#)
        );
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("C:\\My Files\\工具.RS\n./lib.rs:12:4")
        );
        picker.filter("type:url");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["https://site/x.rs?v=1"]"#)
        );
        for query in ["type:uuid", "type:", "name:?", "ext:*", "“unfinished"] {
            picker.filter(query);
            assert_eq!(picker.copy_json(), None, "{query}");
        }
    }

    #[test]
    fn json_copy_round_trips_a_full_snapshot_without_truncating_escapes() {
        let mut picker = QuickSelect::new();
        // A quoted filename in the grid may itself contain an ASCII quote.
        picker.scan("“./report \"final\" 计划.md”");
        assert_eq!(
            picker.copy_json().as_deref(),
            Some(r#"["./report \"final\" 计划.md"]"#)
        );
        for id in 0..MAX_ITEMS {
            picker.scan(&format!(r"C:\{}\{id}.rs", "a\\".repeat(250)));
        }
        assert_eq!(picker.len(), MAX_ITEMS);
        let encoded = picker.copy_json().unwrap();
        let values: Vec<String> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(values.len(), MAX_ITEMS);
        assert_eq!(values.join("\n"), picker.copy_all().unwrap());
    }

    #[test]
    fn path_filters_match_the_whole_copyable_path_and_keep_original_locations() {
        let mut picker = QuickSelect::new();
        let values = [
            "src/İtem.RS:8:3",
            "src/generated/code.rs:8",
            "./src/İtem.rs#L7-L9",
            r"C:\My Files\src\Main.cs(8,3)",
            r"\\server\share\Main.cs(3)",
            "项目 甲/src/lib.rs:7",
            "README.md#L8",
            "src/İtem.RS:9",
        ];
        for value in &values[..7] {
            picker.scan(&format!("\"{value}\""));
        }
        picker.scan_archive(values[7], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("PATH:src/İtem.rs", &[0, 7][..]),
            ("path:src/* -路径：src/generated/* ext:rs", &[0, 7]),
            ("路径：src/* 行号：8 列号：3", &[0]),
            ("来源：历史 path:* 路径：*i\u{307}tem.rs", &[7]),
            ("path:*/src/*.rs", &[2, 5]),
            ("path:*src*generated*code*", &[1]),
            ("path:*src*src*", &[]),
            ("路径：「项目 甲/src/*」", &[5]),
            (r#"path:"c:\my files\*.cs""#, &[3]),
            (r"路径：\\server\*\main.cs", &[4]),
            ("path:readme.md", &[6]),
            ("path:*:8:3", &[]),
            ("path:*#l8", &[]),
            ("path:src/* -path:src/*", &[]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&id| values[id]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
        picker.filter("path:src/İtem.rs");
        assert_eq!(picker.copy_paths().as_deref(), Some("src/İtem.RS"));
        assert_eq!(picker.copy_dirs().as_deref(), Some("src"));
    }

    #[test]
    fn path_wildcard_uses_the_same_eligibility_and_suffix_rules_as_copy_paths() {
        let mut picker = QuickSelect::new();
        picker.scan("src/a.rs:8 src/a.rs:0 ./dir/ ./dir/. ./dir/.. README.md#L2");
        picker.scan("https://site/src/a.rs#L8 file:///src/a.rs host:/src/a.rs:8");
        picker.scan("sandbox:/mnt/data/a.rs#L8 127.0.0.1:8 deadbeef");
        picker.scan_archive("src/hidden.rs:8", std::iter::once(0..5));
        let paths = picker.copy_paths();
        picker.filter("path:*");
        assert_eq!(picker.copy_paths(), paths);
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("src/a.rs:8\nsrc/a.rs:0\nREADME.md#L2")
        );
        picker.filter("path:src/a.rs");
        assert_eq!(picker.copy_all().as_deref(), Some("src/a.rs:8"));
        picker.filter("-路径：*");
        assert!(picker.has_hosts());
        assert_eq!(picker.copy_paths(), None);
        assert_eq!(picker.copy_dirs(), None);
        assert_eq!(picker.copy_row(0), None);
    }

    #[test]
    fn invalid_path_exclusions_disable_every_copy_route_and_recover() {
        let mut picker = QuickSelect::new();
        picker.scan("src/main.rs:8 ./path:src/ https://site/src/main.rs");
        for query in [
            "path:",
            "-路径：『  』",
            "-path:src/\u{200b}*",
            "path:src/* -path:src/?",
            "type:url -路径：“项目 甲",
            "path:「src/*」x",
            "-path:src/*”",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid path"), "{query}");
            assert!(picker.filter_hint().unwrap().contains("path:"));
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_paths(), None);
            assert_eq!(picker.copy_dirs(), None);
            assert_eq!(picker.copy_hosts(), None);
        }
        picker.filter("「path:src/」");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_all().as_deref(), Some("./path:src/"));
    }

    #[test]
    fn directory_patterns_match_whole_components_and_keep_original_locations() {
        let mut picker = QuickSelect::new();
        let values = [
            "src/ui/Main.RS:7:2",
            "./src/generated/x.rs",
            "./mysrc/main.rs",
            r"C:\My Files\SRC\Main.cs(7,3)",
            r"\\server\share\src\main.cpp",
            "https://主机/项目/src/Main.rs?x=3#L7",
            "sandbox:/mnt/data/年度/表格.csv#L8",
            "./İş/README.md",
            "./src/",
            "./dir:src",
            "tests/src/lib.rs:42",
        ];
        for value in &values[..10] {
            picker.scan(&format!("“{value}”"));
        }
        picker.scan_archive(values[10], std::iter::empty());
        assert_eq!(picker.copy_all(), Some(values.join("\n")));
        for (query, ids) in [
            ("DIR:src", &[0, 1, 3, 4, 5, 8, 10][..]),
            ("dir:src ext:rs -dir:generated", &[0, 5, 10]),
            ("目录：src 文件名：main.* 行号：7", &[0, 3, 5]),
            ("dir:src -目录：t* source:history", &[]),
            ("dir:test* 来源：历史 line:42", &[10]),
            ("dir:t**s*t* 目录：t*s*t* -dir:src", &[]),
            ("dir:src -dir:src", &[]),
            ("目录：“my files” dir:s*c", &[3]),
            (r#"dir:"My *" -dir:share"#, &[3]),
            ("dir:share", &[4]),
            ("dir:项目 type:url", &[5]),
            ("dir:年* dir:data", &[6]),
            ("dir:i\u{307}ş", &[7]),
            ("dir:s*ui", &[]),
            ("dir:src -name:*", &[8]),
            ("「dir:src」", &[9]),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            let hits: Vec<_> = ids.iter().map(|&id| values[id]).collect();
            assert_eq!(
                picker.copy_json(),
                (!hits.is_empty()).then(|| serde_json::to_string(&hits).unwrap()),
                "{query}"
            );
        }
    }

    #[test]
    fn directory_filters_skip_authorities_roots_queries_and_filenames() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            "https://src https://src/main.rs https://site?x=/src/a.rs file:///C:/main.rs ",
            "https://site/main.rs?x=/src/file https://site/README#src/file ",
            r"C:\main.rs C:/main.rs \\src\share ./src ../main.rs /main.rs ",
            "README.md#L7 127.0.0.1 deadbeef"
        ));
        assert_eq!(picker.len(), 15);
        let all = picker.copy_all().unwrap();
        for query in ["dir:*", "dir:src", "dir:c:", "dir:.", "dir:.."] {
            picker.filter(query);
            assert_eq!(picker.copy_all(), None, "{query}");
            picker.filter(&format!("-{query}"));
            assert_eq!(picker.copy_all().as_deref(), Some(all.as_str()), "{query}");
        }
    }

    #[test]
    fn invalid_directory_patterns_block_copy_until_corrected() {
        let mut picker = QuickSelect::new();
        picker.scan("src/main.rs tests/main.rs");
        for query in [
            "dir:",
            "-目录：『  』",
            "dir:src/ui",
            "-dir:src\u{200b}",
            r"-dir:src\ui",
            "dir:?",
            "dir:「src」x",
            "name:main.rs -目录：“测试",
            "type:url type:path dir:bad”",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid directory"), "{query}");
            assert!(picker.filter_hint().unwrap().contains("dir:"));
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
            assert_eq!(picker.copy_json(), None);
        }
        picker.filter("-dir:src");
        assert_eq!(picker.filter_error(), None);
        assert_eq!(picker.copy_row(0), None);
        assert_eq!(picker.copy_at(0).as_deref(), Some("tests/main.rs"));
    }

    #[test]
    fn filename_filters_anchor_wildcards_and_copy_original_values() {
        let mut picker = QuickSelect::new();
        let source = r#"src/Main.RS:7:2 ./main.rs/sub.rs ./spec.test.rs README.md#L2-L7 “C:\My Files\年度 报告.PDF” https://主机/Main.rs?file=other.rs#L7 https://main.rs?file=/Main.rs sandbox:/mnt/data/年度.pdf#ref/other.rs ./Main.rs/ 127.0.0.1 deadbeef ./.env ./name:main.rs ./İ.rs"#;
        picker.scan(source);
        for (query, expected) in [
            (
                "NAME:main.rs",
                "src/Main.RS:7:2\nhttps://主机/Main.rs?file=other.rs#L7",
            ),
            ("name:main.rs -类型：链接", "src/Main.RS:7:2"),
            ("文件名：年* 报告 ext:pdf", r"C:\My Files\年度 报告.PDF"),
            ("文件名：“年度 报告.*”", r"C:\My Files\年度 报告.PDF"),
            (
                "name:\"年度 报告.pdf\" type:path",
                r"C:\My Files\年度 报告.PDF",
            ),
            (
                "name:年**度* -name:「* 报告*」",
                "sandbox:/mnt/data/年度.pdf#ref/other.rs",
            ),
            ("name:r*me*md", "README.md#L2-L7"),
            ("name:*ub* name:*.rs", "./main.rs/sub.rs"),
            ("name:.*", "./.env"),
            ("name:i\u{307}.*", "./İ.rs"),
            ("type:address,hash -name:*", "127.0.0.1\ndeadbeef"),
            ("「name:main.rs」", "./name:main.rs"),
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
        for query in [
            "name:main",
            "name:other.rs",
            "name:*.rs*rs",
            "name:main.rs*.rs",
            "name:deadbeef",
            "name:*.pdf -文件名：年*",
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all(), None, "{query}");
            assert_eq!(picker.filter_error(), None);
        }
    }

    #[test]
    fn invalid_filename_patterns_block_all_copy_paths_until_corrected() {
        let mut picker = QuickSelect::new();
        picker.scan("./main.rs ./spec.test.rs");
        for query in [
            "name:",
            "-文件名：",
            "name:「」",
            "-name:『  』",
            "name:src/*.rs",
            "-name:*.r\u{202e}s",
            r"-name:a\b",
            "type:url -name:?",
            "name:\"foo",
            "-name:“年度 报告",
            "name:「x」rs",
            "name:foo”",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid filename"), "{query}");
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("ext:rs -name:*.test.*");
        assert_eq!(picker.copy_all().as_deref(), Some("./main.rs"));
    }

    #[test]
    fn extension_groups_use_the_leaf_but_copy_the_original_location() {
        let mut picker = QuickSelect::new();
        picker.scan(concat!(
            r#"src/main.RS:12:4 README.md#L2-L7 “C:\My Files\mod.rs” ./spec.test.rs "#,
            r#"https://host.rs/release/A.TAR.GZ?src=code.rs#L7 ./src.rs/other "#,
            r#"https://host.rs?src=/fake.rs ./.rs ./note.rs.bak 127.0.0.1 deadbeef "#,
            r#"sandbox:/mnt/data/table%201.CSV ./日志.记录 ./ext:rs "#,
            r#"./file.rs#not-a-line ./file.rs:next ./file.rs/ ./dir#part/a.rs"#,
        ));
        picker.filter("后缀：.RS、md -ext:test.rs");
        assert_eq!(
            picker.copy_all().unwrap(),
            "src/main.RS:12:4\nREADME.md#L2-L7\nC:\\My Files\\mod.rs\n./dir#part/a.rs"
        );
        picker.filter("ext:rs ext:test.rs,md");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./spec.test.rs"));
        assert_eq!(picker.len(), 1);
        picker.filter("扩展名：tar.gz,CSV，记录 -类型：路径");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("https://host.rs/release/A.TAR.GZ?src=code.rs#L7")
        );
        picker.filter("ext:gz type:url");
        assert_eq!(picker.len(), 1);
        picker.filter("type:Path 扩展名:csv,记录");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("sandbox:/mnt/data/table%201.CSV\n./日志.记录")
        );
        picker.filter("type:address,hash -ext:1,rs");
        assert_eq!(picker.copy_all().as_deref(), Some("127.0.0.1\ndeadbeef"));
        picker.filter("ext:.rs “my files”");
        assert_eq!(picker.copy_all().as_deref(), Some(r"C:\My Files\mod.rs"));
        picker.filter("「ext:rs」");
        assert_eq!(picker.copy_all().as_deref(), Some("./ext:rs"));
    }

    #[test]
    fn artifact_fragments_neither_supply_nor_hide_an_extension() {
        let mut picker = QuickSelect::new();
        picker.scan("sandbox:/mnt/data/table.csv#ref/new.rs sandbox:/mnt/data/报告.pdf#page=3 ./dir#part/file.rs");
        picker.filter("ext:rs");
        assert_eq!(picker.copy_all().as_deref(), Some("./dir#part/file.rs"));
        picker.filter("ext:pdf,csv");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("sandbox:/mnt/data/table.csv#ref/new.rs\nsandbox:/mnt/data/报告.pdf#page=3")
        );
    }

    #[test]
    fn extension_filters_handle_combining_marks_and_only_valid_line_ranges() {
        let mut picker = QuickSelect::new();
        picker.scan(
            "./sample.İ ./note.e\u{301} ./x.rs#L0 ./x.rs#L5-L2 ./x.rs#L4294967296 ./x.rs#L2-L5",
        );
        picker.filter("ext:İ,e\u{301}");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./sample.İ\n./note.e\u{301}")
        );
        picker.filter("ext:rs");
        assert_eq!(picker.copy_all().as_deref(), Some("./x.rs#L2-L5"));
    }

    #[test]
    fn folded_search_keys_never_change_the_copied_spelling() {
        let mut picker = QuickSelect::new();
        picker.scan("src/İSTANBUL.rs ./ΣΟΣ-1.RS https://EXAMPLE.TEST/MOD.RS");
        picker.filter("type:path ext:rs");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("src/İSTANBUL.rs\n./ΣΟΣ-1.RS")
        );
        for (query, expected) in [
            ("i\u{307}st", "src/İSTANBUL.rs"),
            ("“σος”", "./ΣΟΣ-1.RS"),
            ("url mod", "https://EXAMPLE.TEST/MOD.RS"),
        ] {
            picker.filter(query);
            assert_eq!(picker.copy_all().as_deref(), Some(expected));
        }
    }

    #[test]
    fn malformed_extension_exclusions_cannot_widen_a_copy() {
        let mut picker = QuickSelect::new();
        picker.scan("./src/main.rs ./tests/foo.test.rs ./main.c++");
        for invalid in [
            "ext:",
            "-后缀：",
            "ext:.",
            "-ext:rs,",
            "ext:rs..ts",
            "-ext:..rs",
            "ext:tar.gz、，gz",
            "-ext:*.ts",
            "ext:/rs",
            "type:url -扩展名：rs,",
            "ext:rs:42",
        ] {
            picker.filter(invalid);
            assert_eq!(
                picker.filter_error(),
                Some("Invalid extension"),
                "{invalid}"
            );
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("Ext:RS,c++ -后缀：test.rs");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./src/main.rs\n./main.c++")
        );
        assert_eq!(picker.filter_error(), None);
    }

    #[test]
    fn quoted_filters_match_contiguous_values_and_never_copy_partial_queries() {
        let mut picker = QuickSelect::new();
        picker.scan(r#""./SRC/年度 报告 1.pdf" "./src/报告 年度.pdf" "./src/年度  报告.pdf" "./type:path" ./plain"#);
        picker.filter("类型：路径 “年度 报告” src");
        assert_eq!(picker.copy_all().as_deref(), Some("./SRC/年度 报告 1.pdf"));
        picker.filter(r#""src/年度" 「年度  报告」 -type:url"#);
        assert_eq!(picker.copy_all().as_deref(), Some("./src/年度  报告.pdf"));
        picker.filter(r#""type:path""#);
        assert_eq!(picker.copy_all().as_deref(), Some("./type:path"));
        picker.filter("「path ./plain」"); // A category label is not part of a value.
        assert_eq!(picker.copy_all(), None);
        picker.filter("报告 年度");
        assert_eq!(picker.len(), 3);
        for bad in [
            r#"""#,
            r#""""#,
            "类型：路径 “年度",
            "「报告”",
            "『  』",
            "“src”pdf",
        ] {
            picker.filter(bad);
            assert_eq!(picker.copy_row(0), None);
            assert_eq!(picker.copy_all(), None);
            assert!(picker.status().contains("Invalid phrase"));
        }
        picker.filter("『plain』");
        assert_eq!(picker.copy_at(0).as_deref(), Some("./plain"));
        assert!(!picker.status().contains("Invalid"));
    }

    #[test]
    fn markdown_label_limit_never_splits_later_paths_on_a_long_line() {
        for target in ["./intro.md", "sandbox:/mnt/data/intro.md"] {
            let link = format!("[说明]({target})");
            // The old label window ended inside 中, making "./src" copyable.
            let padding = " ".repeat(crate::artifact_uri::MAX_URI - link.len() - "./src".len());
            let line = format!("{link}{padding}./src中文.rs ./last");
            let mut picker = QuickSelect::new();
            picker.scan(&line);
            assert_eq!(
                picker.copy_all().unwrap(),
                format!("{target}\n./src中文.rs\n./last")
            );
            assert!(!picker.limited);
        }
    }

    #[test]
    fn inline_links_are_separate_even_inside_prose_and_invalid_targets_are_atomic() {
        let sample = "查看[报告](sandbox:/mnt/data/report v2.pdf \"下载报告\")或其他 [源码](./src/file name.rs#L1-L2)[索引](docs/info.md#L2) [link](sandbox:/mnt/data/bad%xx /tmp/real) ./safe sandbox:/mnt/data/a.pdf【sandbox:/mnt/data/b.pdf】 sandbox:/mnt/data/O'Brien.pdf [nested](./x(1)/a b.rs) [site](https://example.test/a_(b))";
        let expected = [
            "sandbox:/mnt/data/report v2.pdf",
            "./src/file name.rs#L1-L2",
            "docs/info.md#L2",
            "./safe",
            "sandbox:/mnt/data/a.pdf",
            "sandbox:/mnt/data/b.pdf",
            "sandbox:/mnt/data/O'Brien.pdf",
            "./x(1)/a b.rs",
            "https://example.test/a_(b)",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn wrappers_consume_invalid_artifacts_without_leaking_inner_paths() {
        let sample = r"【sandbox:/mnt/data/bad%zz /tmp/false】 [docs](<./d/file one.md>) [artifact](<sandbox:/mnt/data/valid link.md>) ./src/file[1](2).rs [docs](https://docs.test/a 'help') 详见[节\[1\]](./section1.rs) ./ok";
        let expected = [
            "./d/file one.md",
            "sandbox:/mnt/data/valid link.md",
            "./src/file[1](2).rs",
            "https://docs.test/a",
            "./section1.rs",
            "./ok",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn paths_keep_internal_brackets_and_bare_artifacts_stop_at_pipes() {
        let sample = r#"【./报告【终稿】.pdf】 https://x/a【b】.zip ./图“甲《乙》”.png sandbox:/mnt/data/a.txt|./next "sandbox:/mnt/data/one|two.csv""#;
        let expected = [
            "./报告【终稿】.pdf",
            "https://x/a【b】.zip",
            "./图“甲《乙》”.png",
            "sandbox:/mnt/data/a.txt",
            "./next",
            "sandbox:/mnt/data/one|two.csv",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn artifact_tokens_match_hover_boundaries_and_reject_invisible_text() {
        let sample = "附件【sandbox:/mnt/data/报告（第 2 版）.pdf】 [report](sandbox:/mnt/data/report%201.pdf) sandbox:/mnt/data/表（甲）.csv,sandbox:/mnt/data/b.md sandbox:/mnt/data/%E2%80%AE.txt sandbox:/mnt/data/表（坏%zz）.csv \"sandbox:/mnt/data/note 2.txt\" ./next";
        let expected = [
            "sandbox:/mnt/data/报告（第 2 版）.pdf",
            "sandbox:/mnt/data/report%201.pdf",
            "sandbox:/mnt/data/表（甲）.csv",
            "sandbox:/mnt/data/b.md",
            "sandbox:/mnt/data/note 2.txt",
            "./next",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
    }

    #[test]
    fn source_anchors_and_artifacts_keep_their_visible_spelling() {
        let sample = "[code](main.rs#L2-L5) README.md#L7 #L8 invalid.rs#L7-L .#L7 127.0.0.1#L7 main.rs#L7#L8 main.rs#L0 main.rs#L7-L2 (sandbox:/mnt/data/报告%201.pdf) sandbox:/mnt/data/ https://docs.test/a#L7";
        let expected = [
            "main.rs#L2-L5",
            "README.md#L7",
            "sandbox:/mnt/data/报告%201.pdf",
            "https://docs.test/a#L7",
        ];
        let mut picker = QuickSelect::new();
        picker.scan(sample);
        assert_eq!(picker.copy_all().unwrap(), expected.join("\n"));
        picker.filter("type:path");
        assert_eq!(picker.len(), 3);
    }

    #[test]
    fn all_words_and_exact_type_filter_the_same_snapshot_in_any_order() {
        let mut picker = QuickSelect::new();
        picker
            .scan("./src/中文.rs:9 ./src/a.rs:9 https://path.test/src/中文.rs:9 ./tests/中文.rs:9");
        picker.filter("  中文   :9  TyPe:Path\tSRC ");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/中文.rs:9"));
        assert_eq!(picker.copy_row(2), None);
        picker.filter("src type:url");
        assert_eq!(
            picker.copy_at(0).as_deref(),
            Some("https://path.test/src/中文.rs:9")
        );
        picker.filter("type:url type:path");
        assert_eq!(picker.copy_all(), None);
        picker.filter("   ");
        assert_eq!(picker.len(), 4);
    }

    #[test]
    fn type_lists_preserve_snapshot_order_and_intersect_without_widening_on_a_typo() {
        let mut picker = QuickSelect::new();
        picker.scan("./src/中文 https://e.test/src ./src/b 127.0.0.1 deadbeef");
        picker.filter("TyPe:URL,Path,url src");
        assert_eq!(
            picker.copy_all().as_deref(),
            Some("./src/中文\nhttps://e.test/src\n./src/b")
        );
        picker.filter("type:address,path type:hash,address");
        assert_eq!(picker.copy_at(0).as_deref(), Some("127.0.0.1"));
        assert_eq!(picker.len(), 1);
        for query in ["type:path,", "type:,url", "type:path,,url", "type:url,typo"] {
            picker.filter(query);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("");
        assert_eq!(picker.len(), 5);
    }

    #[test]
    fn localized_types_and_exclusions_narrow_the_original_snapshot() {
        let mut picker = QuickSelect::new();
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        picker.scan(&format!(
            "./src/-v https://e.test/src 127.0.0.1 deadbeef {uuid}"
        ));
        picker.filter("类型：路径，网址、URL src -type:Url");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/-v"));
        assert_eq!(picker.copy_row(1), None);
        picker.filter("-类型:路径,链接 -type：哈希");
        assert_eq!(picker.copy_all().unwrap(), format!("127.0.0.1\n{uuid}"));
        picker.filter("type:地址、标识符 -类型：地址");
        assert_eq!(picker.copy_at(0).as_deref(), Some(uuid));
        picker.filter("-v");
        assert_eq!(picker.copy_all().as_deref(), Some("./src/-v"));
        picker.filter("-type:path type:path");
        assert_eq!(picker.copy_all(), None);
        assert_eq!(picker.filter_error(), None);
        for invalid in [
            "-type:",
            "-类型：地址，",
            "type:url -type:path,typo",
            "类型：、路径",
        ] {
            picker.filter(invalid);
            assert_eq!(picker.filter_error(), Some("Invalid type"));
            assert!(picker.status().contains("Invalid"));
            assert_eq!(picker.copy_row(1), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("");
        assert_eq!(picker.len(), 5);
        assert_eq!(picker.filter_error(), None);
    }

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
