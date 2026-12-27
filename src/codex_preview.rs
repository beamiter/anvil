//! Native Codex file preview, kept identical across the five pinned frontends.
//! Only a user gesture in a focused local preview may start a request. Codex
//! uses the desktop portal directly for "open with". Its reversible path view
//! exposes the original file without reading or overwriting the clipboard.
use jterm_core::{char_width::cached_char_width, process};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Internal first step of editing from the chooser. Enter belongs to Codex.
    EditSelection,
    Open,
    Edit,
    Folder,
    Reference,
    Quote,
    Raw,
    Help,
    Add,
    Bundle,
    Links,
    // None exports the whole collection. A slot is zero-based internally.
    Portable(Option<usize>),
    Check,
    Relocate,
    Merge,
    Prune,
    Undo,
    Clear,
    Tool(Tool),
    Click {
        row: usize,
        col: usize,
        double: bool,
    },
}

impl Action {
    pub(crate) fn key(ch: char) -> Option<Self> {
        match ch {
            'o' => Some(Self::Open),
            'e' => Some(Self::Edit),
            'f' => Some(Self::Folder),
            'y' => Some(Self::Reference),
            'x' => Some(Self::Quote),
            'r' => Some(Self::Raw),
            'h' => Some(Self::Help),
            'a' => Some(Self::Add),
            'w' => Some(Self::Bundle),
            'l' => Some(Self::Links),
            '0' => Some(Self::Portable(None)),
            '1'..='8' => Some(Self::Portable(Some((ch as u8 - b'1') as usize))),
            'i' => Some(Self::Check),
            'n' => Some(Self::Relocate),
            '9' => Some(Self::Merge),
            'g' => Some(Self::Prune),
            'u' => Some(Self::Undo),
            'z' => Some(Self::Clear),
            'v' => Some(Self::Tool(Tool::Actions)),
            't' => Some(Self::Tool(Tool::Tree)),
            's' => Some(Self::Tool(Tool::Files)),
            'b' => Some(Self::Tool(Tool::Blame)),
            'd' => Some(Self::Tool(Tool::Diff)),
            _ => None,
        }
    }

    fn local_only(self) -> bool {
        matches!(
            self,
            Self::Help
                | Self::Bundle
                | Self::Links
                | Self::Portable(_)
                | Self::Check
                | Self::Relocate
                | Self::Merge
                | Self::Prune
                | Self::Undo
                | Self::Clear
        )
    }

    // Never defer an editor, external viewer, click or focus transition.
    pub(crate) fn queueable(self) -> bool {
        self.local_only() || matches!(self, Self::Add | Self::Quote | Self::Raw | Self::Reference)
    }
}

/// Only resolved actions may wait behind a file request. No input bytes,
/// paths, clipboard payloads or renderer events survive in this queue.
#[derive(Default, Debug)]
#[allow(dead_code, reason = "Aether already has a per-attachment input queue")]
pub(crate) struct Queue(std::collections::VecDeque<Action>);

#[allow(
    dead_code,
    reason = "Each frontend uses only the queue operations its input loop needs"
)]
impl Queue {
    pub(crate) const LIMIT: usize = 128;

    // Even a local action can recheck several files. Leave room for paint
    // and focus events between batches without dropping the remaining FIFO.
    pub(crate) fn yield_frame(completed: usize, elapsed: Duration) -> bool {
        completed >= 8 || elapsed >= Duration::from_millis(5)
    }

    pub(crate) fn push(&mut self, action: Action) -> bool {
        if !action.queueable() || self.len() >= Self::LIMIT {
            return false;
        }
        self.0.push_back(action);
        true
    }

    pub(crate) fn pop(&mut self) -> Option<Action> {
        self.0.pop_front()
    }

    /// Reuse only a confirmed capture on the just-restored selection.
    /// Clear, undo, copy and every other gesture end the run. If reading
    /// the source failed, the next Add still gets its own attempt.
    pub(crate) fn pop_after_capture(&mut self, collected: bool) -> Option<Action> {
        if collected {
            while self.0.front() == Some(&Action::Add) {
                self.0.pop_front();
            }
        }
        self.pop()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resume {
    Waiting,
    Ready,
    Cancel,
}

// Only these fixed startup actions are available from the preview. Neither a
// filename nor any source text becomes part of a Vim command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Actions,
    Tree,
    Files,
    Blame,
    Diff,
}

impl Tool {
    fn command(self) -> &'static str {
        match self {
            Self::Actions => "if exists(':VimrcActions') == 2 | execute 'VimrcActions' | endif",
            Self::Tree => "if exists(':SimpleTree') == 2 | silent! call simpletree#Toggle($JTERM_VIM9_ROOT) | endif",
            Self::Files => "if exists(':SimpleFinderFiles') == 2 | execute 'SimpleFinderFiles' | endif",
            Self::Blame => "if exists(':SimpleGitBlame') == 2 | execute 'SimpleGitBlame' | endif",
            Self::Diff => "if exists(':SimpleGitDiff') == 2 | execute 'SimpleGitDiff' | endif",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lines {
    first: u32,
    last: u32,
}

impl Lines {
    fn single(line: u32) -> Self {
        Self {
            first: line,
            last: line,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VimStart {
    lines: Option<Lines>,
    tool: Option<Tool>,
    column: Option<usize>,
}

// Only the workbench's literal file grammar is eligible. Keep the path after
// '--', including for the Flatpak wrapper. Ordinary shell launches pass None.
pub(crate) fn position_vim(args: &mut Vec<String>, start: Option<VimStart>) {
    let Some(start) = start else { return };
    let [.., mode, sep, file] = args.as_slice() else {
        return;
    };
    if mode != "-N" || sep != "--" || !Path::new(file).is_absolute() {
        return;
    }
    let mut extra = Vec::new();
    let lines = start
        .lines
        .filter(|lines| (1..=i32::MAX as u32).contains(&lines.first));
    if let Some(lines) = lines {
        let Lines { first, last } = lines;
        extra.push(format!("+{first}"));
        // A temporary window-local match preserves the user's selection,
        // search pattern and registers. Don't retain a match in another file.
        if last > first && last <= i32::MAX as u32 && last - first < 256 {
            extra.extend([
                "-c".into(),
                format!("let w:jterm_codex_range = matchaddpos('Visual', range({first},{last}), -1)"),
                "-c".into(),
                "autocmd BufLeave,InsertEnter <buffer> ++once if exists('w:jterm_codex_range') | silent! call matchdelete(w:jterm_codex_range) | unlet! w:jterm_codex_range | endif".into(),
            ]);
        }
    }
    // Vim's own filetype rules are case sensitive on Linux.
    if Path::new(file)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext != "tsx" && ext.eq_ignore_ascii_case("tsx"))
    {
        extra.extend([
            "-c".into(),
            "if empty(&l:filetype) | setfiletype typescriptreact | endif".into(),
        ]);
    }
    // A workbench may resize the PTY during startup. With splitkeep=screen
    // and scrolloff, that can clamp +line to the initial view. Center once
    // after the first layout and before the plugin opens its own windows.
    if lines.is_some() || start.tool.is_some() {
        // SimpleGit creates its bound window asynchronously. Center it on
        // the first cursor event so a final resize cannot shift blame rows.
        if lines.is_some() && start.tool == Some(Tool::Blame) {
            extra.extend([
                "-c".into(),
                concat!(
                    "autocmd CursorMoved simplegit://blame/* ++once ",
                    "if exists('b:simplegit_blame_src') | ",
                    "call winrestview({'topline':max([1,line('.')-winheight(0)/2])}) | ",
                    "syncbind | endif"
                )
                .into(),
            ]);
        }
        let mut commands = Vec::new();
        if let Some(Lines { first, .. }) = lines {
            if let Some(col) = start.column.filter(|col| *col > 0) {
                commands.push(format!("keepjumps call cursor({first},{col})"));
                commands.push("execute 'keepjumps normal! zvzz'".into());
            } else {
                commands.push(format!("execute 'keepjumps normal! {first}Gzvzz'"));
            }
        }
        if let Some(tool) = start.tool {
            commands.push(tool.command().to_owned());
        }
        extra.extend([
            "-c".into(),
            format!(
                "autocmd VimEnter <buffer> ++once ++nested {}",
                commands.join(" | ")
            ),
        ]);
    }
    args.splice(args.len() - 2..args.len() - 2, extra);
}

// A Markdown source link is useful both in Codex and in a review. Encode
// syntax in the target separately from the human-readable filename.
fn reference(path: &Path, lines: Option<Lines>) -> Option<String> {
    use std::fmt::Write;
    let mut label = String::new();
    for ch in path.file_name()?.to_str()?.chars() {
        if "\\[]*_\u{60}<>".contains(ch) {
            label.push('\\');
        }
        label.push(ch);
    }
    let mut href = String::new();
    for ch in path.to_str()?.chars() {
        if ch.is_ascii() && !(ch.is_ascii_alphanumeric() || "/-_~.".contains(ch)) {
            write!(href, "%{:02X}", ch as u8).ok()?;
        } else {
            href.push(ch);
        }
    }
    if let Some(Lines { first, last }) = lines {
        write!(label, ":{first}").ok()?;
        write!(href, "#L{first}").ok()?;
        if last > first {
            write!(label, "-{last}").ok()?;
            write!(href, "-L{last}").ok()?;
        }
    }
    Some(format!("[{label}]({href})"))
}

#[path = "codex_preview/collection.rs"]
mod collection;
pub(crate) use collection::Collection;

#[path = "codex_preview/sandbox.rs"]
pub(crate) mod sandbox;

#[path = "codex_preview/source.rs"]
mod source;
use source::Location;

// Number cells are dim, right justified, and followed by a space. Never
// interpret a number in the source itself or a wrapped continuation as a hit.
fn gutter(text: &str) -> Option<(std::ops::Range<usize>, u32)> {
    let source = text.trim_start_matches(' ');
    let start = text.len() - source.len();
    let digits = source.bytes().take_while(u8::is_ascii_digit).count();
    let end = start + digits;
    if end > 10 || source.starts_with('0') || !(text.len() == end || text[end..].starts_with(' ')) {
        return None;
    }
    let line = source[..digits].parse::<u32>().ok()?;
    (line <= i32::MAX as u32).then_some((start..end, line))
}

#[derive(Clone, Debug)]
struct Body {
    rows: Vec<String>,
    highlight: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Preview {
    started: Instant,
    child: i32,
    foreground: i32,
    chooser: Option<Chooser>,
    header: String,
    divider: Option<usize>,
    clicked_tab: Option<String>,
    action: Action,
    gutter_click: Option<(usize, usize)>,
    body: Option<Body>,
    location: Option<Location>,
}

#[derive(Debug, PartialEq, Eq)]
enum PathFrame {
    Other,
    Visible,
    Interrupted,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Poll {
    /// The chooser became a focused reader. Send the first path toggle now.
    ShowPath,
    Waiting,
    Cancel,
    /// Toggle the path view back even when the path is incomplete or invalid.
    Restore(Option<Target>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Feedback {
    Notice(&'static str),
    Copy { text: String, message: &'static str },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Vim(PathBuf, Option<VimStart>),
    Copy { text: String, message: &'static str },
    Notice(&'static str),
    Collect(collection::Excerpt),
    System(PathBuf),
}

// The PTY foreground group can be the npm launcher or the binary itself.
// A title, OSC hint, shell command containing "codex" or remote output alone
// cannot authorize a local file open.
pub(crate) fn foreground_codex(child: i32) -> Option<i32> {
    let pid = process::foreground_pgid_via_stat(child)?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    match exe.file_name()?.to_str()? {
        "codex" => {}
        "node" | "nodejs" => {
            let args = process::read_proc_cmdline(pid)?;
            let script = Path::new(args.get(1)?);
            if script.file_name()? != "codex.js"
                && !(script.is_absolute()
                    && script.file_name()? == "codex"
                    && script.canonicalize().ok()?.file_name()? == "codex.js")
            {
                return None;
            }
        }
        _ => return None,
    }
    (process::foreground_pgid_via_stat(pid) == Some(pid)).then_some(pid)
}

fn width(text: &str) -> usize {
    text.chars().map(cached_char_width).sum()
}

// Use cell positions, not byte offsets. The conversation to the left may
// contain wide characters, and the path itself may contain '│'.
fn panel(row: &str, divider: Option<usize>) -> Option<&str> {
    let text = if let Some(column) = divider {
        // Padded chat rows usually reach the divider without a width lookup.
        // For mixed text, measure up to each actual bar, including zero-width
        // marks on the previous glyph. A bar inside source text is not a split.
        let prefix = row.as_bytes().get(..column)?;
        if prefix.iter().all(|b| matches!(b, b' '..=b'~')) {
            row[column..].strip_prefix('│')?
        } else {
            let mut rest = row;
            let mut remaining = column;
            loop {
                let (left, right) = rest.split_once('│')?;
                remaining = remaining.checked_sub(width(left))?;
                if remaining == 0 {
                    break right;
                }
                remaining -= 1;
                rest = right;
            }
        }
    } else {
        row
    };
    Some(text.strip_prefix(' ').unwrap_or(text).trim_end_matches(' '))
}

// The overflow arrow occupies the left margin that panel() normally
// removes. It shifts header hit-testing but never adds a column of code.
fn overflow_margin(header: &str) -> usize {
    usize::from(header.starts_with("‹ "))
}

// Single clicks still belong to Codex. On a double click, accept only the
// title inside a closable tab. The first click may have selected a different
// tab, so verify its displayed name against the path before dispatch.
fn tab_at(header: &str, mut col: usize) -> Option<&str> {
    // The overflow button takes two cells before the first visible tab.
    let mut rest = if let Some(tabs) = header.strip_prefix("‹ ") {
        col = col.checked_sub(2)?;
        tabs
    } else {
        header
    };
    // Only a standalone close glyph ends a tab. Dimensions such as
    // 640×480 are common in the filenames of generated pictures and pages.
    while let Some((index, _)) = rest.match_indices('×').find(|&(i, _)| {
        let after = &rest[i + '×'.len_utf8()..];
        rest[..i].ends_with(' ') && (after.is_empty() || after.starts_with(' '))
    }) {
        let tab = &rest[..index];
        let start = tab.len() - tab.trim_start_matches(' ').len();
        let title = tab.trim_matches(' ');
        if title.is_empty() {
            return None;
        }
        let end = start + width(title);
        if (start..end).contains(&col) {
            return Some(title);
        }
        let padding = tab.len() - tab.trim_end_matches(' ').len();
        col = col.checked_sub(end + padding + 1)?;
        rest = &rest[index + '×'.len_utf8()..];
    }
    None
}

fn matches_name(label: &str, path: &Path) -> bool {
    fn component(label: &str, name: &str) -> bool {
        name == label
            || label.split_once('…').is_some_and(|(start, end)| {
                !start.is_empty()
                    && name.len() > start.len() + end.len()
                    && name.starts_with(start)
                    && name.ends_with(end)
            })
    }

    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return false;
    };
    let matches = |label: &str| {
        let Some((dir, file)) = label.rsplit_once('/') else {
            return component(label, name);
        };
        // For duplicate names Codex keeps the distinguishing ancestor
        // and filename, dropping shared intermediate directories first.
        if dir.is_empty() || !component(file, name) {
            return false;
        }
        if dir.contains('/') {
            return parent.ends_with(dir);
        }
        parent
            .ancestors()
            .filter_map(|p| p.file_name()?.to_str())
            .any(|part| component(dir, part))
    };
    // A numeric ordinal disambiguates labels that still collide after
    // truncation. Check the literal name first (':' is legal on Linux).
    matches(label)
        || label.split_once(':').is_some_and(|(index, title)| {
            !index.is_empty()
                && !index.starts_with('0')
                && index.bytes().all(|b| b.is_ascii_digit())
                && title.contains(['/', '…'])
                && matches(title)
        })
}

// Codex 0.180 uses the same Enter hint for side chats and files. The label
// is only a cross-check. The reader supplies the actual path after Enter.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chooser {
    row: usize,
    label: String,
    directory_row: Option<String>,
}

impl Chooser {
    fn focused(rows: &[&str]) -> Option<(Self, Option<usize>, String)> {
        let footer = *rows.last()?;
        let divider = footer.rsplit_once('│').map(|(left, _)| width(left));
        let hint = panel(footer, divider)?;
        if !hint.starts_with("enter open · esc back · p path")
            && !matches!(hint, "enter open · esc back …" | "enter open …")
        {
            return None;
        }
        let line = |i: usize| panel(rows.get(i)?, divider);
        let header = line(0)?;
        // Scrolling can move both the title and the Files heading offscreen.
        if !header.ends_with("+  ›") || (line(2)? != "Open in sidebar" && !line(1)?.ends_with('↑'))
        {
            return None;
        }
        let mut selected = (1..rows.len() - 1)
            .filter_map(|row| line(row)?.strip_prefix("› · ").map(|label| (row, label)));
        let (row, label) = selected.next()?;
        if selected.next().is_some() {
            return None;
        }
        let choice = Self {
            row,
            label: label.into(),
            directory_row: line(row + 1)?.strip_prefix("    ").map(str::to_owned),
        };
        if !choice
            .labels()
            .any(|(name, _)| !desktop_file(Path::new(name), true))
        {
            return None;
        }
        Some((choice, divider, header.into()))
    }

    // Codex 0.180 stacks the directory in narrow panes. In wide panes
    // the two-space separator is legal inside either field. Defer choosing
    // a split until both parts can be checked against the reader's path.
    fn labels(&self) -> impl Iterator<Item = (&str, &str)> {
        let label = self.label.as_str();
        let stacked = self.directory_row.as_deref().map(|dir| (label, dir));
        let inline = label
            .match_indices("  ")
            .map(move |(at, _)| (&label[..at], &label[at + 2..]));
        stacked
            .into_iter()
            .chain(inline.take_while(move |_| stacked.is_none()))
            .map(|(name, dir)| (name.trim_end(), dir.trim()))
            .filter(|(name, dir)| !name.is_empty() && !dir.is_empty())
    }

    fn matches(&self, path: &Path) -> bool {
        !desktop_file(path, true)
            && path.parent().is_some_and(|parent| {
                self.labels().any(|(name, dir)| {
                    matches_name(name, path) && Self::matches_folder(dir, parent)
                })
            })
    }

    fn matches_folder(folder: &str, parent: &Path) -> bool {
        if folder == "Project root" || parent.ends_with(folder) {
            return true;
        }
        // A clipped directory must still agree with the visible parts.
        // The chooser shows a project-relative path, the reader an absolute one.
        let Some((start, end)) = folder.split_once('…') else {
            return false;
        };
        if start.is_empty() && end.is_empty() {
            return false;
        }
        let agrees = |dir: &str| {
            dir.len() > start.len() + end.len() && dir.starts_with(start) && dir.ends_with(end)
        };
        agrees("Project root")
            || parent.to_str().is_some_and(|dir| {
                agrees(dir) || dir.match_indices('/').any(|(i, _)| agrees(&dir[i + 1..]))
            })
    }

    // The path hint is already visible while Codex is loading a file.
    // Wait for the actual reader before capturing its location or sending p.
    fn opening(rows: &[&str], divider: Option<usize>) -> bool {
        rows.first()
            .and_then(|row| panel(row, divider))
            .is_some_and(|header| header.contains('×'))
            && rows
                .get(1)
                .and_then(|row| panel(row, divider))
                .is_some_and(|line| line.ends_with(" Opening…"))
            && rows
                .last()
                .and_then(|row| panel(row, divider))
                .is_some_and(|hint| hint.starts_with("c copy path · p show path"))
    }
}

struct FocusedPanel {
    divider: Option<usize>,
    header: String,
    clicked_tab: Option<String>,
    separator: usize,
    hints: String,
}

fn focused_panel(rows: &[&str], click: Option<(usize, usize)>) -> Option<FocusedPanel> {
    // Codex separates up to four hint rows from the document with a blank
    // row. Text above that boundary may itself be a copy of the help bar.
    let row = rows
        .iter()
        .rev()
        .take(4)
        .find(|row| row.contains("c copy path"))?;
    let divider = row.rsplit_once('│').map(|(left, _)| width(left));
    let first = rows.len().saturating_sub(5);
    let bottom = rows[first..]
        .iter()
        .map(|row| panel(row, divider))
        .collect::<Option<Vec<_>>>()?;
    let gap = bottom.iter().rposition(|row| row.is_empty())?;
    let separator = first + gap;
    let header = panel(rows.first()?, divider)?;
    let footer = &bottom[gap + 1..];
    let hints = footer.join(" ");
    // At 20–24 columns the zoomed 0.179 reader elides "p show path".
    // Only this exact two-row layout still has a verifiable return page.
    // Below 20 even "p/esc hide path" disappears, so never send p there.
    let compact = divider.is_none()
        && footer == ["esc close", "c copy path …"]
        && header.ends_with(" +  ›")
        // panel() trims one leading and two trailing cells.
        && (20..=24).contains(&(width(header) - overflow_margin(header) + 3));
    if !hints.contains("c copy path")
        || (!compact && !hints.contains("p show path"))
        || hints.contains("focus sidebar")
        || hints.contains("hide path")
        || hints.contains("esc cancel")
        || hints.contains("enter/q close")
        || bottom
            .iter()
            .any(|row| row.contains("File changed. Reopen preview."))
        || !(hints.starts_with("esc close")
            || hints.starts_with("esc clear highlight")
            || hints.starts_with("f show in folder")
            || (hints.starts_with("c copy path") && hints.contains("f show in folder")))
    {
        return None;
    }
    if !header.contains('×') {
        return None;
    }
    let mut clicked_tab = None;
    if let Some((0, col)) = click {
        let offset = divider.map_or(1, |x| x + 2) - overflow_margin(header);
        clicked_tab = Some(tab_at(header, col.checked_sub(offset)?)?.to_owned());
    } else if let Some((line, col)) = click {
        let row = rows.get(line)?;
        let (prefix, _) = row.rsplit_once("o open with…")?;
        let start = width(prefix);
        if line <= separator
            || start < divider.unwrap_or(0)
            || !(start..start + width("o open with…")).contains(&col)
        {
            return None;
        }
    }
    Some(FocusedPanel {
        divider,
        header: header.to_owned(),
        clicked_tab,
        separator,
        hints,
    })
}

impl Preview {
    pub(crate) fn begin(screen: &str, pid: i32, action: Action) -> Option<Self> {
        // Most candidate keys are ordinary composer input. Inspect only the
        // footer in that case, without indexing the entire painted screen.
        if !screen.lines().rev().take(4).any(|row| {
            row.contains("c copy path") || (action == Action::Edit && row.contains("enter open"))
        }) {
            return None;
        }
        let rows: Vec<_> = screen.lines().collect();
        // Only e may promote a highlighted file to a reader for editing.
        if action == Action::Edit {
            if let Some((chooser, divider, header)) = Chooser::focused(&rows) {
                return Some(Self {
                    started: Instant::now(),
                    child: pid,
                    foreground: foreground_codex(pid)?,
                    chooser: Some(chooser),
                    header,
                    divider,
                    clicked_tab: None,
                    action: Action::EditSelection,
                    gutter_click: None,
                    body: None,
                    location: None,
                });
            }
        }
        Self::begin_reader(&rows, pid, action)
    }

    fn begin_reader(rows: &[&str], pid: i32, action: Action) -> Option<Self> {
        let mut gutter_click = None;
        let click = match action {
            Action::Click {
                row: 0,
                col,
                double: true,
            } => Some((0, col)),
            Action::Click { row: 0, .. } => return None,
            Action::Click {
                row,
                col,
                double: true,
            } => {
                gutter_click = Some((row, col));
                None
            }
            Action::Click {
                row,
                col,
                double: false,
            } => Some((row, col)),
            _ => None,
        };
        let FocusedPanel {
            divider,
            header,
            clicked_tab,
            separator,
            hints,
        } = focused_panel(rows, click)?;
        if action == Action::Folder && hints.contains("f show in folder") {
            return None; // Keep Codex's own desktop portal when advertised.
        }
        let source = rows.get(1..separator)?;
        if let Some((line, col)) = gutter_click {
            let (range, _) = gutter(panel(source.get(line - 1)?, divider)?)?;
            if !range.contains(&col.checked_sub(divider.map_or(1, |x| x + 2))?) {
                return None;
            }
        }
        let foreground = foreground_codex(pid)?;
        let body = Body {
            // Local shortcuts only need the already verified sidebar focus.
            rows: if action.local_only() || action == Action::Folder {
                Vec::new()
            } else {
                source
                    .iter()
                    .map(|row| panel(row, divider).unwrap_or_default().to_owned())
                    .collect()
            },
            highlight: hints.contains("esc clear highlight"),
        };
        Some(Self {
            started: Instant::now(),
            child: pid,
            foreground,
            chooser: None,
            header,
            clicked_tab,
            divider,
            action,
            gutter_click,
            body: Some(body),
            location: None,
        })
    }

    pub(crate) fn initial_byte(&self) -> u8 {
        if self.action == Action::EditSelection {
            b'\r'
        } else {
            b'p'
        }
    }

    pub(crate) fn queueable(&self) -> bool {
        self.action.queueable()
    }

    pub(crate) fn expired(&self) -> bool {
        // Beyond two seconds only a verified return from the temporary path
        // page is allowed. No action, file read or clipboard write is revived.
        let limit = if self.queueable() { 5 } else { 2 };
        self.started.elapsed() > Duration::from_secs(limit)
    }

    pub(crate) fn action_timed_out(&self) -> bool {
        self.started.elapsed() > Duration::from_secs(2)
    }

    pub(crate) fn matches_foreground(&self, group: i32) -> bool {
        group == self.foreground
    }

    fn live(&self, pid: i32) -> bool {
        pid == self.child
            && !self.expired()
            && foreground_codex(pid).is_some_and(|group| self.matches_foreground(group))
    }

    pub(crate) fn same_job(&self, other: &Self) -> bool {
        self.child == other.child && self.matches_foreground(other.foreground)
    }

    fn path_frame(&self, rows: &[&str]) -> PathFrame {
        let cell = |i: usize| rows.get(i).and_then(|row| panel(row, self.divider));
        let path_page = cell(2) == Some("File path");
        // A stale return hint can survive on one footer row while the
        // other already belongs to chat or search. Cancel in both phases.
        // In the reader only the last line is guaranteed to be a hint.
        let mut hide = false;
        let mut complete = true;
        for row in rows.iter().rev().take(if path_page { 2 } else { 1 }) {
            let Some(hint) = panel(row, self.divider) else {
                complete = false;
                continue;
            };
            if hint.contains("focus sidebar") || hint.contains("esc cancel") {
                return PathFrame::Interrupted;
            }
            hide |= hint.contains("p/esc hide path");
        }
        if path_page && complete && hide && cell(0) == Some(self.header.as_str()) {
            PathFrame::Visible
        } else {
            PathFrame::Other
        }
    }

    fn resume_frame(&self, rows: &[&str]) -> Resume {
        if self.action == Action::EditSelection {
            return if Chooser::focused(rows).is_some_and(|(choice, divider, header)| {
                self.chooser.as_ref() == Some(&choice)
                    && self.divider == divider
                    && self.header == header
            }) {
                Resume::Ready
            } else {
                Resume::Cancel
            };
        }
        match self.path_frame(rows) {
            PathFrame::Visible => return Resume::Waiting,
            PathFrame::Interrupted => return Resume::Cancel,
            PathFrame::Other => {}
        }
        if focused_panel(rows, None)
            .is_some_and(|panel| panel.header == self.header && panel.divider == self.divider)
        {
            Resume::Ready
        } else {
            Resume::Cancel
        }
    }

    /// A successful write of the second p does not mean the reader is back.
    /// Wait for the focused source panel before interpreting another gesture.
    pub(crate) fn restored(&self, screen: &str, pid: i32) -> Resume {
        if self.action_timed_out() || !self.live(pid) {
            return Resume::Cancel;
        }
        self.resume_frame(&screen.lines().collect::<Vec<_>>())
    }

    #[allow(
        dead_code,
        reason = "Aether waits on the original request in its WebView FIFO"
    )]
    pub(crate) fn can_enqueue(&self, screen: &str, pid: i32) -> bool {
        self.queueable() && self.restored(screen, pid) != Resume::Cancel
    }

    pub(crate) fn poll(
        &mut self,
        screen: &str,
        pid: i32,
        style: impl Fn(usize, usize) -> Option<(bool, bool, bool)>,
    ) -> Poll {
        if !self.live(pid) {
            return Poll::Cancel;
        }
        if self.action == Action::EditSelection {
            // Wait for Codex to do the open. Never send p to a chooser,
            // composer, search field or unrelated panel after the Enter.
            let rows: Vec<_> = screen.lines().collect();
            if self.resume_frame(&rows) == Resume::Ready || Chooser::opening(&rows, self.divider) {
                return Poll::Waiting;
            }
            let Some(mut reader) = Self::begin_reader(&rows, pid, Action::Edit) else {
                return Poll::Cancel;
            };
            if !self.same_job(&reader) || reader.divider != self.divider || !reader.capture(style) {
                return Poll::Cancel;
            }
            reader.chooser = self.chooser.take();
            reader.started = self.started;
            *self = reader;
            return Poll::ShowPath;
        }
        self.poll_frame(screen)
    }

    fn poll_frame(&self, screen: &str) -> Poll {
        let rows: Vec<_> = screen.lines().collect();
        match self.path_frame(&rows) {
            PathFrame::Interrupted => return Poll::Cancel,
            PathFrame::Other => {
                return if rows.first().and_then(|row| panel(row, self.divider))
                    == Some(self.header.as_str())
                {
                    Poll::Waiting
                } else {
                    Poll::Cancel
                };
            }
            PathFrame::Visible => {}
        }
        if self.action_timed_out() {
            return Poll::Restore(None);
        }
        let path = path_view(&rows, self.divider).filter(|path| {
            self.chooser
                .as_ref()
                .is_none_or(|choice| choice.matches(path))
                && self
                    .clicked_tab
                    .as_deref()
                    .is_none_or(|tab| matches_name(tab, path))
        });
        Poll::Restore(path.and_then(|path| {
            if self.action == Action::Add {
                Some(collection::capture(self, path))
            } else {
                target(path, self.action, self.location.as_ref())
            }
        }))
    }
}

fn path_view(rows: &[&str], divider: Option<usize>) -> Option<PathBuf> {
    // Codex wraps at '/' or at the last available cell. A long path can
    // silently clip against the footer. Require a terminating blank row.
    let mut path = String::new();
    for row in rows.get(4..rows.len().checked_sub(1)?)? {
        let line = panel(row, divider)?;
        if line.is_empty() {
            return (!path.is_empty()).then(|| PathBuf::from(path));
        }
        if path.len() + line.len() > 4096
            || line.contains('�')
            || line.chars().any(|ch| {
                ch.is_control()
                    || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
            })
        {
            return None;
        }
        path.push_str(line);
    }
    None
}

fn target(path: PathBuf, action: Action, location: Option<&Location>) -> Option<Target> {
    if action.local_only()
        || matches!(action, Action::Add | Action::EditSelection)
        || !path.is_absolute()
        || !path.is_file()
    {
        return None;
    }
    if action == Action::Folder {
        return Some(Target::System(path.parent()?.to_owned()));
    }
    if matches!(action, Action::Quote | Action::Raw) {
        return Some(
            location
                .and_then(|loc| loc.copy(&path, action))
                .unwrap_or(Target::Notice(
                    "Could not verify complete visible lines. Clipboard unchanged.",
                )),
        );
    }
    if action == Action::Reference {
        let span = location.and_then(|pos| pos.numbers().or_else(|| pos.position(&path).0));
        return Some(Target::Copy {
            text: reference(&path, span)?,
            message: "Markdown reference copied",
        });
    }
    let tool = if let Action::Tool(tool) = action {
        Some(tool)
    } else {
        None
    };
    let edit_source = tool.is_some()
        || action == Action::Edit
        || matches!(
            action,
            Action::Click {
                row: 1..,
                double: true,
                ..
            }
        );
    if desktop_file(&path, edit_source) {
        return Some(Target::System(path));
    }
    let (lines, column) = location.map(|pos| pos.position(&path)).unwrap_or_default();
    Some(Target::Vim(
        path,
        Some(VimStart {
            lines,
            tool,
            column,
        }),
    ))
}

fn html_page(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["html", "htm", "xhtml"]
                .iter()
                .any(|name| ext.eq_ignore_ascii_case(name))
        })
}

fn desktop_file(path: &Path, edit_source: bool) -> bool {
    if html_page(path) {
        return !edit_source;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // Keep TypeScript (.ts) and go.mod editable despite their media aliases.
    const WEB: &[&str] = &["mhtml", "mht", "tsx"];
    const IMAGE: &[&str] = &[
        "png", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "svg", "svgz", "bmp", "ico", "icns",
        "tif", "tiff", "avif", "heic", "heif", "jp2", "jxl", "apng", "ppm", "pgm", "pbm", "pnm",
        "exr", "psd", "xcf", "xpm", "tga", "dng", "cr2", "cr3", "arw", "nef", "orf", "raf", "rw2",
    ];
    const AUDIO: &[&str] = &[
        "mp3", "mp2", "wav", "flac", "aac", "ogg", "oga", "opus", "m4a", "m4b", "m4r", "wma",
        "aiff", "aif", "alac", "mid", "midi", "weba", "amr", "ape", "ac3", "m3u", "m3u8", "mka",
        "au", "dts", "dsf", "wv", "spx",
    ];
    const VIDEO: &[&str] = &[
        "mp4", "mkv", "webm", "mov", "m4v", "avi", "mpeg", "mpg", "ogv", "flv", "wmv", "3gp",
        "3g2", "m2ts", "mts", "vob", "asf", "rm", "rmvb", "qt", "divx", "f4v", "mjpeg",
    ];
    const DOCUMENT: &[&str] = &[
        "pdf", "epub", "djvu", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp",
    ];
    if edit_source && (WEB.contains(&ext.as_str()) || ext == "svg") {
        return false;
    }
    [WEB, IMAGE, AUDIO, VIDEO, DOCUMENT]
        .iter()
        .any(|formats| formats.contains(&ext.as_str()))
}

pub(crate) fn open_system(path: &Path) -> io::Result<()> {
    if path.is_absolute() && path.is_dir() {
        return launch_system(path);
    }
    if !path.is_absolute() || !desktop_file(path, false) || !path.is_file() {
        return Err(io::Error::other("Invalid local preview target"));
    }
    if html_page(path) {
        // Keep WebKit and page scripts out of the terminal process. If there is
        // no system Python, retain the existing desktop opener.
        if let Ok(child) = html_command(path).spawn() {
            return reap_viewer(child);
        }
    }
    launch_system(path)
}

fn html_command(path: &Path) -> Command {
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-c", include_str!("codex_preview/html_preview.py")])
        .arg(path)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    command
}

fn launch_system(path: &Path) -> io::Result<()> {
    let child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    reap_viewer(child)
}

fn reap_viewer(mut child: std::process::Child) -> io::Result<()> {
    std::thread::Builder::new()
        .name("codex-file-viewer".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_is_native_and_only_lowercase_e_requests_an_edit() {
        for key in ['\r', '\n', 'E'] {
            assert_eq!(Action::key(key), None);
        }
        assert_eq!(Action::key('e'), Some(Action::Edit));
    }

    #[test]
    fn editing_a_selection_requires_a_focused_file_not_a_chat_or_a_preview() {
        let mut rows = [
            "会话│                +  ›",
            "    │",
            "    │ Open in sidebar",
            "    │",
            "    │   + New side chat",
            "    │ Files  2",
            "    │ › · 文 档.rs",
            "    │     src",
            "    │ enter open · esc back · p path …",
        ];
        let (choice, divider, _) = Chooser::focused(&rows).unwrap();
        assert_eq!(divider, Some(4));
        assert_eq!(choice.row, 6);
        assert!(choice.matches(Path::new("/work/src/文 档.rs")));
        assert!(!choice.matches(Path::new("/work/tests/文 档.rs")));
        assert!(!choice.matches(Path::new("/work/src/demo.rs")));
        assert!(!Action::EditSelection.queueable());
        assert!(focused_panel(&rows, None).is_none());
        for footer in [
            "    │ back · ^x s focus sidebar · open · path",
            "    │ esc close · c copy path · p show path",
            "    │ f3 next · esc cancel",
        ] {
            rows[8] = footer;
            assert!(Chooser::focused(&rows).is_none());
        }
        rows[8] = "    │ enter open · esc back …";
        assert!(Chooser::focused(&rows).is_some());
        for other in [
            "    │ › + New side chat",
            "    │ › · logo.png",
            "    │   · demo.rs",
        ] {
            rows[6] = other;
            assert!(Chooser::focused(&rows).is_none());
        }
    }

    #[test]
    fn scrolled_chooser_checks_the_name_and_waits_for_the_reader() {
        let mut rows = [
            " main.rs ×                           +  ›",
            "   · previous.rs  src                   ↑",
            " › · appl…n.TSX  Project root",
            "",
            " enter open · esc back · p path · ↑/↓ move …",
        ];
        let (choice, divider, _) = Chooser::focused(&rows).unwrap();
        assert!(choice.matches(Path::new("/work/application.TSX")));
        assert!(!choice.matches(Path::new("/work/another.TSX")));
        rows[0] = " main.rs × appl…n.TSX ×              +  ›";
        rows[1] = " ◌ Opening…";
        rows[2] = "";
        rows[4] = " c copy path · p show path";
        assert!(Chooser::opening(&rows, divider));
        assert!(focused_panel(&rows, None).is_none());
        rows[1] = " export const App = () => <div />;";
        rows[4] = " esc close · c copy path · p show path";
        assert!(!Chooser::opening(&rows, divider));
        assert!(focused_panel(&rows, None).is_some());
    }

    #[test]
    fn inline_chooser_checks_spaces_in_both_fields_against_the_real_path() {
        let mut rows = [
            "                       +  ›",
            "",
            " Open in sidebar",
            " Files  3",
            " › · 文  档.rs  Project root",
            "   · plain.rs  Project root",
            " enter open · esc back · p path …",
        ];
        let (choice, _, _) = Chooser::focused(&rows).unwrap();
        assert!(choice.matches(Path::new("/work/文  档.rs")));
        assert!(!choice.matches(Path::new("/work/文 档.rs")));
        rows[4] = " › · my  file.rs  tools  dir/src";
        let (choice, _, _) = Chooser::focused(&rows).unwrap();
        assert!(choice.matches(Path::new("/work/tools  dir/src/my  file.rs")));
        assert!(!choice.matches(Path::new("/work/tools dir/src/my  file.rs")));
        rows[4] = " › · widget.rs  packages/mobile/… spaces/inner/src";
        let (choice, _, _) = Chooser::focused(&rows).unwrap();
        assert!(choice.matches(Path::new(
            "/work/packages/mobile/application/with spaces/inner/src/widget.rs"
        )));
        assert!(!choice.matches(Path::new(
            "/work/packages/server/application/with spaces/inner/src/widget.rs"
        )));
    }

    #[test]
    fn a_clipped_chooser_folder_still_distinguishes_same_named_files() {
        let mut choice = Chooser {
            row: 3,
            label: "view.rs".into(),
            directory_row: Some("界面/…/src".into()),
        };
        let path = Path::new("/work/界面/mobile/src/view.rs");
        assert!(choice.matches(path));
        assert!(!choice.matches(Path::new("/work/旧界面/mobile/src/view.rs")));
        assert!(!choice.matches(Path::new("/work/界面/mobile/tests/view.rs")));
        choice.directory_row = Some("…/src".into());
        assert!(choice.matches(path));
        choice.directory_row = Some("界面/mo…".into());
        assert!(choice.matches(path));
        choice.directory_row = Some("…".into());
        assert!(!choice.matches(path));
    }

    #[test]
    fn external_actions_require_return_to_the_focused_reader_before_timeout() {
        let mut request = Preview {
            started: Instant::now(),
            child: -1,
            foreground: -1,
            chooser: None,
            header: "view.rs ×".into(),
            divider: None,
            clicked_tab: None,
            action: Action::Edit,
            gutter_click: None,
            body: None,
            location: None,
        };
        let mut next = request.clone();
        assert!(request.same_job(&next));
        next.foreground += 1;
        assert!(!request.same_job(&next));
        next = request.clone();
        next.child += 1;
        assert!(!request.same_job(&next));
        for action in [
            Action::Edit,
            Action::Open,
            Action::Folder,
            Action::Tool(Tool::Tree),
        ] {
            request.action = action;
            assert!(!request.queueable());
            let mut rows = [
                " view.rs ×",
                "",
                " File path",
                "",
                " /src/view.rs",
                "",
                " p/esc hide path · c copy path",
            ];
            assert_eq!(request.resume_frame(&rows), Resume::Waiting);
            rows[6] = " ^x s focus sidebar";
            assert_eq!(request.poll_frame(&rows.join("\n")), Poll::Cancel);
            rows[6] = " p/esc hide path · c copy path";
            for hint in [" ^x s focus sidebar", " esc cancel"] {
                rows[5] = hint;
                assert_eq!(request.path_frame(&rows), PathFrame::Interrupted);
                assert_eq!(request.poll_frame(&rows.join("\n")), Poll::Cancel);
                assert_eq!(request.resume_frame(&rows), Resume::Cancel);
            }
            rows[2] = " fn render() {}";
            rows[5] = "";
            rows[6] = " esc close · c copy path · p show path";
            assert_eq!(request.resume_frame(&rows), Resume::Ready);
            rows[0] = " other.rs ×";
            assert_eq!(request.resume_frame(&rows), Resume::Cancel);
            rows[0] = " view.rs ×";
            request.started = Instant::now() - Duration::from_secs(3);
            assert!(request.expired());
            assert_eq!(
                request.restored(&rows.join("\n"), request.child),
                Resume::Cancel
            );
            request.started = Instant::now();
        }
    }

    #[test]
    fn local_actions_yield_on_either_the_count_or_time_budget() {
        assert!(!Queue::yield_frame(7, Duration::from_micros(4999)));
        assert!(Queue::yield_frame(8, Duration::ZERO));
        assert!(Queue::yield_frame(1, Duration::from_millis(5)));
        let mut queue = Queue::default();
        assert!(queue.push(Action::Merge));
        assert!(queue.push(Action::Portable(None)));
        assert_eq!(queue.pop_after_capture(true), Some(Action::Merge));
        assert_eq!(queue.pop(), Some(Action::Portable(None)));
    }

    #[test]
    fn reuse_a_verified_capture_only_for_immediately_adjacent_adds() {
        use Action::{Add, Bundle, Clear, Undo};
        let mut queue = Queue::default();
        for _ in 0..Queue::LIMIT - 1 {
            assert!(queue.push(Add));
        }
        assert!(queue.push(Bundle));
        assert_eq!(queue.pop_after_capture(true), Some(Bundle));
        assert!(queue.is_empty());
        for key in [Add, Add, Clear, Add, Undo, Add, Add] {
            assert!(queue.push(key));
        }
        assert_eq!(queue.pop_after_capture(false), Some(Add));
        assert_eq!(queue.pop_after_capture(true), Some(Clear));
        assert_eq!(queue.pop(), Some(Add));
        assert_eq!(queue.pop_after_capture(true), Some(Undo));
        assert_eq!(queue.pop(), Some(Add));
        assert_eq!(queue.pop_after_capture(true), None);
    }

    #[test]
    fn only_html_pages_use_an_isolated_viewer_with_a_literal_path() {
        for name in ["index.HTML", "test.HtM", "page.xhtml"] {
            assert!(html_page(Path::new(name)));
            assert!(!desktop_file(Path::new(name), true));
        }
        for name in [
            "archive.mhtml",
            "ui.tsx",
            "image.svg",
            "page.html.bak",
            ".html",
        ] {
            assert!(!html_page(Path::new(name)));
        }
        let path = Path::new("/tmp/网页 & '100%' #1.html");
        let command = html_command(path);
        assert_eq!(command.get_program(), "/usr/bin/python3");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args.len(), 4);
        assert_eq!(args[0], "-I");
        assert_eq!(args[1], "-c");
        assert_eq!(args[3], path.as_os_str());
        assert!(open_system(Path::new("relative.html")).is_err());
    }

    #[test]
    fn only_desktop_formats_bypass_the_editor() {
        for name in [
            "index.HTML",
            "ui.tsx",
            "图片.WeBp",
            "a.flac",
            "v.MP4",
            "d.pdf",
            "d.odt",
        ] {
            assert!(desktop_file(Path::new(name), false), "{name}");
        }
        for name in [
            "README.md",
            "main.ts",
            "go.mod",
            "a.tsx.bak",
            ".vimrc",
            "Makefile",
            "文 档.rs",
        ] {
            assert!(!desktop_file(Path::new(name), false), "{name}");
        }
        assert_eq!(target(PathBuf::from("/"), Action::Open, None), None);
        assert_eq!(
            target(PathBuf::from("Cargo.toml"), Action::Open, None),
            None
        );
    }

    #[test]
    fn only_hit_the_name_or_the_open_hint_in_a_focused_preview() {
        let mut rows = [
            "汉字│ 文 档.rs × app…TSX ×   +",
            "    │",
            "    │ esc close · c copy path",
            "    │ p show path · o open with…",
        ];
        let hit = |col| focused_panel(&rows, Some((0, col))).and_then(|r| r.clicked_tab);
        assert_eq!(hit(6).as_deref(), Some("文 档.rs"));
        assert_eq!(hit(15), None); // ×
        assert_eq!(hit(17).as_deref(), Some("app…TSX"));
        assert!(matches_name("app…TSX", Path::new("/x/application.TSX")));
        assert!(!matches_name("app…TSX", Path::new("/x/main.TSX")));
        assert!(focused_panel(&rows, Some((3, 21))).is_some());
        assert!(focused_panel(&rows, Some((3, 6))).is_none());
        assert!(Preview::begin(&rows.join("\n"), -1, Action::Open).is_none());
        rows[2] = "    │ focus sidebar · c copy path";
        assert!(focused_panel(&rows, None).is_none());
    }

    #[test]
    fn sidebar_boundaries_follow_display_cells_including_combining_marks() {
        assert_eq!(panel("abc │ main.rs ×", Some(4)), Some("main.rs ×"));
        assert_eq!(panel("中│e\u{301}│ a│b ", Some(4)), Some("a│b"));
        assert_eq!(panel("中│e\u{301}│ a│b", Some(3)), None);
        assert_eq!(panel("中│e\u{301}│ a│b", Some(1)), None);
        assert_eq!(panel("short", Some(80)), None);
    }

    #[test]
    fn dimensions_inside_titles_are_not_close_buttons() {
        let first = "图表 640×480.html";
        let next = "数据.csv";
        let header = format!("{first}  ×  {next} ×    +  ›");
        for col in 0..width(first) {
            assert_eq!(tab_at(&header, col), Some(first));
        }
        let end = width(first);
        for col in end..end + 5 {
            assert_eq!(tab_at(&header, col), None);
        }
        assert_eq!(tab_at(&header, end + 5), Some(next));
        assert_eq!(tab_at("draft×2.html", 2), None);
    }

    #[test]
    fn collection_gestures_require_a_live_selection_only_for_add() {
        let mut collection = Collection::default();
        assert_eq!(Action::key('９'), None);
        assert_eq!(Action::key('１'), None);
        for (key, action) in [
            ('a', Action::Add),
            ('w', Action::Bundle),
            ('l', Action::Links),
            ('0', Action::Portable(None)),
            ('1', Action::Portable(Some(0))),
            ('8', Action::Portable(Some(7))),
            ('i', Action::Check),
            ('n', Action::Relocate),
            ('9', Action::Merge),
            ('g', Action::Prune),
            ('u', Action::Undo),
            ('z', Action::Clear),
        ] {
            assert_eq!(Action::key(key), Some(action));
            if key.is_ascii_alphabetic() {
                assert_eq!(Action::key(key.to_ascii_uppercase()), None);
            }
            let mut preview = Preview {
                started: Instant::now(),
                child: -1,
                foreground: -1,
                chooser: None,
                header: String::new(),
                divider: None,
                clicked_tab: None,
                action,
                gutter_click: None,
                location: None,
                body: Some(Body {
                    rows: vec!["unmarked".into()],
                    highlight: false,
                }),
            };
            assert!(preview.capture(|_, _| Some((false, false, false))));
            // Help, empty collections and unsupported additions consume
            // the shortcut without sending a synthetic key to the PTY.
            assert!(matches!(
                collection.local(&preview),
                Some(Feedback::Notice(_))
            ));
        }
    }

    #[test]
    fn search_and_stale_file_errors_never_activate_shortcuts() {
        let mut rows = [
            " app.rs ×",
            " esc close · c copy path · p show path",
            " more text",
            " another row",
            "",
            " f3 next · esc cancel",
        ];
        assert!(focused_panel(&rows, None).is_none());
        rows[4] = " File changed. Reopen preview.";
        rows[5] = " f show in folder · c copy path · p show path";
        assert!(focused_panel(&rows, None).is_none());
    }

    #[test]
    fn a_document_mentioning_shortcuts_cannot_claim_search_selection_or_input() {
        let mut rows = [
            "会话│ demo.rs ×",
            "    │ 20 esc close · c copy path · p show path    ↓",
            "    │",
            "    │ Find:",
            "    │ Type to find · full transcript · esc cancel",
        ];
        assert!(focused_panel(&rows, None).is_none());
        rows[3] = "    │";
        for last in [
            "    │ v mark · enter/q close",
            "    │ ^x s focus sidebar",
            "    │ Find: esc close · c copy path · p show path",
        ] {
            rows[4] = last;
            assert!(focused_panel(&rows, None).is_none());
        }
        rows[3] = "    │ esc clear highlight";
        rows[4] = "    │ c copy path …";
        assert!(focused_panel(&rows, None).is_none());
        rows[4] = "    │ c copy path · p show path …";
        let preview = focused_panel(&rows, None).unwrap();
        assert_eq!(preview.separator, 2);
        assert_eq!(
            preview.hints,
            "esc clear highlight c copy path · p show path …"
        );
    }

    #[test]
    fn zoomed_reader_accepts_only_the_confirmed_two_row_compact_footer() {
        // Codex 0.179.0. At 19 columns the return hint becomes just "…".
        let mut rows = [
            " hello.rs  ×  +  ›",
            " one",
            " two",
            "",
            " esc close",
            " c copy path …",
        ];
        for title in [" hello.rs  ×  +  ›", " hello.rs   ×     +  ›"] {
            rows[0] = title;
            let preview = focused_panel(&rows, None).unwrap();
            assert_eq!(preview.separator, 3);
            assert_eq!(preview.divider, None);
            assert_eq!(
                focused_panel(&rows, Some((0, 1)))
                    .unwrap()
                    .clicked_tab
                    .as_deref(),
                Some("hello.rs")
            );
        }
        for title in [
            " hello.rs ×  +  ›",
            " hello.rs   ×      +  ›",
            " hello.rs ×      +",
            " hello.rs   ×     +",
        ] {
            rows[0] = title;
            assert!(focused_panel(&rows, None).is_none(), "{title:?}");
        }
        rows[0] = " hello.rs  ×  +  ›";
        for (first, second) in [
            (" Find: x", " c copy path …"),
            (" esc clear highlight", " c copy path …"),
            (" esc close", " c copy path"),
            (" esc close", " c copy path · …"),
            (" esc close · c copy path …", " ↑/↓ read …"),
            ("", " c copy path …"),
            ("", " ^x s focus sidebar"),
            ("", " v mark · enter/q close"),
            ("", " p/esc hide path …"),
        ] {
            rows[4] = first;
            rows[5] = second;
            assert!(focused_panel(&rows, None).is_none(), "{first:?} {second:?}");
        }
        let divided = rows.map(|line| format!("chat│{line}"));
        let mut divided = divided.each_ref().map(String::as_str);
        divided[4] = "chat│ esc close";
        divided[5] = "chat│ c copy path …";
        assert!(focused_panel(&divided, None).is_none());
    }

    #[test]
    fn paths_must_be_complete_and_preserve_cell_boundaries() {
        let mut rows = [
            "",
            "",
            "",
            "",
            "汉字│ /tmp/a b/",
            "    │ 文│档.rs",
            "    │",
            "    │ p/esc hide path",
        ];
        assert_eq!(
            path_view(&rows, Some(4)),
            Some(PathBuf::from("/tmp/a b/文│档.rs"))
        );
        assert!(path_view(&rows, Some(3)).is_none());
        assert!(path_view(&rows[..7], Some(4)).is_none());
        rows[5] = "    │ file\u{202e}.rs";
        assert!(path_view(&rows, Some(4)).is_none());
    }

    #[test]
    fn only_explicit_edits_override_the_web_viewer() {
        for name in ["index.HTM", "index.xhtml", "app.tsx", "vector.svg"] {
            assert!(desktop_file(Path::new(name), false));
            assert!(!desktop_file(Path::new(name), true));
        }
        for name in ["a.mp3", "b.mp4", "c.pdf", "d.png"] {
            assert!(desktop_file(Path::new(name), true));
        }
        assert_eq!(Action::key('f'), Some(Action::Folder));
        assert_eq!(Action::key('E'), None);
    }

    #[test]
    fn position_is_a_numeric_argument_before_the_literal_filename() {
        let args = ["vim", "-S", "/tmp/runtime", "-N", "--", "/tmp/文 | x.rs"].map(str::to_owned);
        for line in [None, Some(0), Some(u32::MAX)] {
            let mut argv = args.to_vec();
            position_vim(
                &mut argv,
                line.map(|n| VimStart {
                    lines: Some(Lines::single(n)),
                    column: None,
                    tool: None,
                }),
            );
            assert_eq!(argv, args);
        }
        let mut argv = args.to_vec();
        position_vim(
            &mut argv,
            Some(VimStart {
                column: None,
                lines: Some(Lines::single(42)),
                tool: None,
            }),
        );
        assert_eq!(&argv[3..6], ["-N", "+42", "-c"]);
        assert!(argv[6].contains("VimEnter <buffer> ++once"));
        assert!(argv[6].contains("normal! 42Gzvzz"));
        assert_eq!(&argv[7..], ["--", "/tmp/文 | x.rs"]);
    }

    #[test]
    fn highlighted_row_beats_scroll_and_an_exact_gutter_click_beats_both() {
        let mut preview = Preview {
            started: Instant::now(),
            child: -1,
            foreground: -1,
            chooser: None,
            header: String::new(),
            divider: Some(20),
            clicked_tab: None,
            action: Action::Open,
            gutter_click: None,
            location: None,
            body: Some(Body {
                rows: [" 39 abc", "    wrapped", " 40 def", " 41 ghi"]
                    .map(str::to_owned)
                    .to_vec(),
                highlight: true,
            }),
        };
        let style = |row, col| Some((col == 23, row == 3 && col >= 26, false));
        let capture = |mut p: Preview| {
            assert!(p.capture(style));
            p.location
                .and_then(|pos| pos.position(Path::new("/")).0)
                .map(|s| s.first)
        };
        assert_eq!(capture(preview.clone()), Some(40));
        let mut range = preview.clone();
        assert!(range.capture(|row, col| Some((col == 23, row >= 3 && col >= 26, false))));
        assert!(matches!(
            range
                .location
                .and_then(|loc| loc.position(Path::new("/")).0),
            Some(Lines {
                first: 40,
                last: 41
            })
        ));
        preview.body.as_mut().unwrap().highlight = false;
        assert_eq!(capture(preview.clone()), Some(39));
        preview.gutter_click = Some((4, 24));
        assert_eq!(capture(preview.clone()), Some(41));
        assert!(!preview.capture(|_, _| Some((false, false, false))));
    }

    #[test]
    fn tools_keep_the_filename_literal_and_require_the_workbench() {
        let path = "/tmp/文 | x.TSX";
        for (key, tool) in [
            ('v', Tool::Actions),
            ('t', Tool::Tree),
            ('s', Tool::Files),
            ('b', Tool::Blame),
            ('d', Tool::Diff),
        ] {
            assert_eq!(Action::key(key), Some(Action::Tool(tool)));
            assert_eq!(Action::key(key.to_ascii_uppercase()), None);
            let start = Some(VimStart {
                lines: Some(Lines {
                    first: 42,
                    last: 45,
                }),
                column: None,
                tool: Some(tool),
            });
            let mut args = ["vim", "-N", "--", path].map(str::to_owned).to_vec();
            position_vim(&mut args, start);
            assert_eq!(args[2], "+42");
            assert!(args[4].contains("range(42,45)"));
            assert!(args.iter().any(|arg| arg.contains("typescriptreact")));
            let launch = &args[args.len() - 3];
            assert!(launch.contains("42Gzvzz"));
            assert!(launch.ends_with(tool.command()));
            assert_eq!(
                args.iter().any(|arg| arg.contains("syncbind")),
                tool == Tool::Blame
            );
            assert_eq!(args[args.len() - 2..], ["--", path]);
            assert!(args[..args.len() - 1].iter().all(|arg| !arg.contains(path)));

            let shell = ["sh", "-c", "--", path].map(str::to_owned);
            let mut args = shell.to_vec();
            position_vim(&mut args, start);
            assert_eq!(args, shell);
        }
    }

    #[test]
    fn references_escape_markdown_and_url_characters_separately() {
        assert_eq!(Action::key('y'), Some(Action::Reference));
        let path = Path::new("/a b/文[x]#(5%).rs");
        assert_eq!(
            reference(
                path,
                Some(Lines {
                    first: 42,
                    last: 45
                })
            )
            .as_deref(),
            Some(r"[文\[x\]#(5%).rs:42-45](/a%20b/文%5Bx%5D%23%285%25%29.rs#L42-L45)"),
        );
        let file = Path::new("/tmp/a.rs");
        assert_eq!(reference(file, None).unwrap(), "[a.rs](/tmp/a.rs)");
        assert_eq!(
            reference(file, Some(Lines::single(9))).unwrap(),
            "[a.rs:9](/tmp/a.rs#L9)"
        );
    }

    #[test]
    fn overflow_and_duplicate_tabs_keep_their_directory_identity() {
        let rows = [
            "    │‹  notes.md ×   pla….txt ×     +  ›",
            "    │",
            "    │ esc close · c copy path",
            "    │ p show path · ↑/↓ read · f3 find …",
        ];
        let hit = |col| focused_panel(&rows, Some((0, col))).and_then(|r| r.clicked_tab);
        assert_eq!(hit(7), None);
        assert_eq!(hit(8).as_deref(), Some("notes.md"));
        assert_eq!(hit(15).as_deref(), Some("notes.md"));
        assert_eq!(hit(16), None);
        let header = "‹  1:f…ld/g…d ×   2:f…ld/g…d ×    +  ›";
        for col in [0, 1, 2, 13, 14, 15, 34, 37] {
            assert_eq!(tab_at(header, col), None, "col {col}");
        }
        assert_eq!(tab_at(header, 3), Some("1:f…ld/g…d"));
        let second = tab_at(header, 25).unwrap();
        assert_eq!(second, "2:f…ld/g…d");
        assert!(matches_name(
            second,
            Path::new("/w/feature-beta-build/guide.md")
        ));
        assert!(!matches_name(second, Path::new("/w/other/guide.md")));
        assert!(!matches_name(
            second,
            Path::new("/w/feature-beta-build/main.rs")
        ));

        let path = Path::new("/w/featureB/shared/guide.md");
        for title in [
            "featureB/shared/guide.md",
            "featureB/guide.md",
            "fe…eB/g…md",
        ] {
            assert!(matches_name(title, path), "{title}");
        }
        for title in [
            "featureA/guide.md",
            "fe…eA/g…md",
            "x:fe…eB/g…md",
            "1:guide.md",
            "…",
        ] {
            assert!(!matches_name(title, path), "{title}");
        }
        assert!(matches_name("1:guide.md", Path::new("/w/1:guide.md")));
    }
}
