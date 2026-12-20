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
    Open,
    Edit,
    Folder,
    Reference,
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
            'v' => Some(Self::Tool(Tool::Actions)),
            't' => Some(Self::Tool(Tool::Tree)),
            's' => Some(Self::Tool(Tool::Files)),
            'b' => Some(Self::Tool(Tool::Blame)),
            'd' => Some(Self::Tool(Tool::Diff)),
            _ => None,
        }
    }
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
            commands.push(format!("execute 'keepjumps normal! {first}Gzvzz'"));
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

#[derive(Clone, Debug)]
enum Location {
    Number(Lines),
    // A narrow Codex pane suppresses the entire line-number gutter.
    Text(Vec<String>),
}

impl Location {
    fn resolve(self, path: &Path) -> Option<Lines> {
        let fragments = match self {
            Self::Number(lines) => return Some(lines),
            Self::Text(fragments) => fragments,
        };
        use std::io::Read;
        const LIMIT: u64 = 512 * 1024;
        if std::fs::metadata(path).ok()?.len() > LIMIT {
            return None;
        }
        let mut source = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(LIMIT + 1)
            .read_to_string(&mut source)
            .ok()?;
        if source.len() as u64 > LIMIT {
            return None;
        }
        resolve_text(&source, &fragments)
    }
}

// Multiple highlighted rows disambiguate common lines like "}" or "return".
// Wrapped visual rows are not source lines. If the full span cannot be
// confirmed, fall back to a unique first line or Vim's normal restoration.
fn resolve_text(source: &str, fragments: &[String]) -> Option<Lines> {
    let first = fragments.first()?;
    if fragments.iter().all(String::is_empty) {
        return None;
    }
    let rows: Vec<_> = source.lines().map(str::trim).collect();
    if fragments.len() > 1 {
        let pivot = fragments.iter().position(|f| !f.is_empty())?;
        let candidates = rows
            .windows(fragments.len())
            .enumerate()
            .filter(|(_, group)| group[pivot] == fragments[pivot]);
        let mut hit = None;
        for (i, (index, group)) in candidates.enumerate() {
            if i >= 256 {
                return None;
            }
            if group == fragments {
                if hit.is_some() {
                    return None;
                }
                hit = Some(Lines {
                    first: index as u32 + 1,
                    last: (index + fragments.len()) as u32,
                });
            }
        }
        if hit.is_some() {
            return hit;
        }
    }
    if first.is_empty() {
        return None;
    }
    let mut hits = rows.iter().enumerate().filter(|(_, line)| {
        **line == first.as_str() || (first.len() >= 8 && line.starts_with(first))
    });
    let (index, _) = hits.next()?;
    hits.next()
        .is_none()
        .then_some(Lines::single(index as u32 + 1))
}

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

impl Preview {
    /// Capture the line before 'p' replaces the source. Use the actual frame
    /// that owns the input. Theme colors vary with OSC 11 and truecolor.
    pub(crate) fn capture(&mut self, style: impl Fn(usize, usize) -> Option<(bool, bool)>) -> bool {
        let Some(body) = self.body.take() else {
            return false;
        };
        let left = self.divider.map_or(1, |x| x + 2);
        let mut first = None;
        for (index, text) in body.rows.iter().enumerate() {
            let row = index + 1;
            let number = gutter(text)
                .filter(|(range, _)| style(row, left + range.start).is_some_and(|(dim, _)| dim));
            if let Some((clicked, col)) = self.gutter_click {
                if clicked != row {
                    continue;
                }
                if let Some((digits, line)) = number {
                    if col.checked_sub(left).is_some_and(|x| digits.contains(&x)) {
                        self.location = Some(Location::Number(Lines::single(line)));
                        return true;
                    }
                }
                return false;
            }
            let start = number.as_ref().map_or(0, |(digits, _)| digits.end + 1);
            let marked = body.highlight && style(row, left + start).is_some_and(|(_, bg)| bg);
            if marked {
                if let Some((_, line)) = number {
                    match self.location.as_mut() {
                        Some(Location::Number(span)) if line == span.last + 1 => span.last = line,
                        None => self.location = Some(Location::Number(Lines::single(line))),
                        _ => break,
                    }
                } else {
                    let fragment = text
                        .strip_suffix(['↑', '↓'])
                        .unwrap_or(text)
                        .trim()
                        .to_owned();
                    match self.location.as_mut() {
                        Some(Location::Text(rows)) if rows.len() < 256 => rows.push(fragment),
                        None => self.location = Some(Location::Text(vec![fragment])),
                        Some(Location::Number(_)) => continue, // wrapped row
                        _ => break,
                    }
                }
            } else if self.location.is_some() {
                if number.is_some() || matches!(self.location, Some(Location::Text(_))) {
                    break;
                }
            } else if first.is_none() {
                if let Some((_, line)) = number {
                    first = Some(Location::Number(Lines::single(line)));
                } else if row == 1 && text.ends_with('↑') {
                    first = Some(Location::Text(vec![text
                        .trim_end_matches('↑')
                        .trim()
                        .to_owned()]));
                }
            }
            if !body.highlight && first.is_some() {
                break;
            }
        }
        if self.location.is_none() {
            // On unscrolled files let Vim restore its last edit position.
            self.location =
                first.filter(|pos| !matches!(pos, Location::Number(Lines { first: 1, .. })));
        }
        self.gutter_click.is_none()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Preview {
    started: Instant,
    child: i32,
    foreground: i32,
    header: String,
    divider: Option<usize>,
    clicked_tab: Option<String>,
    action: Action,
    gutter_click: Option<(usize, usize)>,
    body: Option<Body>,
    location: Option<Location>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Poll {
    Waiting,
    Cancel,
    /// Toggle the path view back even when the path is incomplete or invalid.
    Restore(Option<Target>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Vim(PathBuf, Option<VimStart>),
    Reference(String),
    System(PathBuf),
}

// The PTY foreground group can be the npm launcher or the binary itself.
// A title, OSC hint, shell command containing "codex" or remote output alone
// cannot authorize a local file open.
fn foreground_codex(child: i32) -> Option<i32> {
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
        let index = row
            .char_indices()
            .scan(0usize, |x, (index, ch)| {
                let start = *x;
                *x += cached_char_width(ch);
                Some((index, start))
            })
            .find(|&(_, x)| x == column)?
            .0;
        row[index..].strip_prefix('│')?
    } else {
        row
    };
    Some(text.strip_prefix(' ').unwrap_or(text).trim_end_matches(' '))
}

// Single clicks still belong to Codex. On a double click, accept only the
// title inside a closable tab. The first click may have selected a different
// tab, so verify its displayed name against the path before dispatch.
fn tab_at(header: &str, mut col: usize) -> Option<&str> {
    let mut rest = header;
    while let Some((tab, next)) = rest.split_once('×') {
        let start = width(tab) - width(tab.trim_start());
        let title = tab.trim();
        if (start..start + width(title)).contains(&col) {
            return Some(title);
        }
        col = col.checked_sub(width(tab) + 1)?;
        rest = next;
    }
    None
}

fn matches_name(label: &str, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name == label
        || label.split_once('…').is_some_and(|(start, end)| {
            !start.is_empty() && name.starts_with(start) && name.ends_with(end)
        })
}

fn focused_panel(
    rows: &[&str],
    click: Option<(usize, usize)>,
) -> Option<(Option<usize>, String, Option<String>)> {
    let first = rows.len().saturating_sub(8);
    let footer = &rows[first..];
    let row = footer
        .iter()
        .rev()
        .find(|row| row.contains("c copy path"))?;
    let divider = row.rsplit_once('│').map(|(left, _)| width(left));
    let hints = footer
        .iter()
        .filter_map(|row| panel(row, divider))
        .collect::<Vec<_>>()
        .join(" ");
    if !hints.contains("c copy path")
        || !hints.contains("p show path")
        || hints.contains("focus sidebar")
        || hints.contains("hide path")
        || !(hints.contains("esc close")
            || hints.contains("esc clear highlight")
            || hints.contains("f show in folder"))
    {
        return None;
    }
    let header = panel(rows.first()?, divider)?;
    if !header.contains('×') {
        return None;
    }
    let mut clicked_tab = None;
    if let Some((0, col)) = click {
        let offset = divider.map_or(1, |x| x + 2);
        clicked_tab = Some(tab_at(header, col.checked_sub(offset)?)?.to_owned());
    } else if let Some((line, col)) = click {
        let row = rows.get(line)?;
        let (prefix, _) = row.rsplit_once("o open with…")?;
        let start = width(prefix);
        if line < first
            || start < divider.unwrap_or(0)
            || !(start..start + width("o open with…")).contains(&col)
        {
            return None;
        }
    }
    Some((divider, header.to_owned(), clicked_tab))
}

impl Preview {
    pub(crate) fn begin(screen: &str, pid: i32, action: Action) -> Option<Self> {
        let rows: Vec<_> = screen.lines().collect();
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
        let (divider, header, clicked_tab) = focused_panel(&rows, click)?;
        let mut highlight = false;
        let mut end = rows.len();
        for row in (rows.len().saturating_sub(8)..rows.len()).rev() {
            let Some(hint) = panel(rows[row], divider) else {
                continue;
            };
            if action == Action::Folder && hint.contains("f show in folder") {
                return None; // Keep Codex's own desktop portal when advertised.
            }
            if hint.contains("esc close")
                || hint.contains("esc clear highlight")
                || hint.contains("c copy path")
            {
                highlight |= hint.contains("esc clear highlight");
                end = row;
            }
        }
        let source = rows.get(1..end)?;
        if let Some((line, col)) = gutter_click {
            let (range, _) = gutter(panel(source.get(line - 1)?, divider)?)?;
            if !range.contains(&col.checked_sub(divider.map_or(1, |x| x + 2))?) {
                return None;
            }
        }
        let foreground = foreground_codex(pid)?;
        let body = Body {
            rows: source
                .iter()
                .map(|row| panel(row, divider).unwrap_or_default().to_owned())
                .collect(),
            highlight,
        };
        Some(Self {
            started: Instant::now(),
            child: pid,
            foreground,
            header,
            clicked_tab,
            divider,
            action,
            gutter_click,
            body: Some(body),
            location: None,
        })
    }

    pub(crate) fn poll(&self, screen: &str, pid: i32) -> Poll {
        if pid != self.child
            || self.started.elapsed() > Duration::from_secs(2)
            || foreground_codex(pid) != Some(self.foreground)
        {
            return Poll::Cancel;
        }
        let rows: Vec<_> = screen.lines().collect();
        let cell = |i: usize| rows.get(i).and_then(|row| panel(row, self.divider));
        if cell(0) != Some(self.header.as_str()) {
            return Poll::Cancel;
        }
        if cell(2) != Some("File path")
            || !rows
                .iter()
                .rev()
                .take(2)
                .filter_map(|row| panel(row, self.divider))
                .any(|hint| hint.contains("p/esc hide path"))
        {
            return Poll::Waiting;
        }
        let path = path_view(&rows, self.divider).filter(|path| {
            self.clicked_tab
                .as_deref()
                .is_none_or(|tab| matches_name(tab, path))
        });
        Poll::Restore(path.and_then(|path| target(path, self.action, self.location.clone())))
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

fn target(path: PathBuf, action: Action, location: Option<Location>) -> Option<Target> {
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    if action == Action::Folder {
        return Some(Target::System(path.parent()?.to_owned()));
    }
    if action == Action::Reference {
        let span = location.and_then(|pos| pos.resolve(&path));
        return reference(&path, span).map(Target::Reference);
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
    let lines = location.and_then(|pos| pos.resolve(&path));
    Some(Target::Vim(path, Some(VimStart { lines, tool })))
}

fn desktop_file(path: &Path, edit_source: bool) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // Keep TypeScript (.ts) and go.mod editable despite their media aliases.
    const WEB: &[&str] = &["html", "htm", "xhtml", "mhtml", "mht", "tsx"];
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
    if !path.is_absolute() || !(path.is_dir() || (desktop_file(path, false) && path.is_file())) {
        return Err(io::Error::other("Invalid local preview target"));
    }
    let mut child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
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
        let hit = |col| focused_panel(&rows, Some((0, col))).and_then(|r| r.2);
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
                    tool: None,
                }),
            );
            assert_eq!(argv, args);
        }
        let mut argv = args.to_vec();
        position_vim(
            &mut argv,
            Some(VimStart {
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
        let style = |row, col| Some((col == 23, row == 3 && col >= 26));
        let capture = |mut p: Preview| {
            assert!(p.capture(style));
            p.location
                .and_then(|pos| pos.resolve(Path::new("/")))
                .map(|s| s.first)
        };
        assert_eq!(capture(preview.clone()), Some(40));
        let mut range = preview.clone();
        assert!(range.capture(|row, col| Some((col == 23, row >= 3 && col >= 26))));
        assert!(matches!(
            range.location,
            Some(Location::Number(Lines {
                first: 40,
                last: 41
            }))
        ));
        preview.body.as_mut().unwrap().highlight = false;
        assert_eq!(capture(preview.clone()), Some(39));
        preview.gutter_click = Some((4, 24));
        assert_eq!(capture(preview.clone()), Some(41));
        assert!(!preview.capture(|_, _| Some((false, false))));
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
    fn narrow_ranges_disambiguate_repeated_and_blank_rows() {
        let source = "    return\n}\n\n    return\n    // done\n}\n";
        let span = ["return", "// done"].map(str::to_owned);
        assert_eq!(
            resolve_text(source, &span),
            Some(Lines { first: 4, last: 5 })
        );
        assert_eq!(resolve_text(source, &span[..1]), None);
        assert_eq!(resolve_text(&source.repeat(2), &span), None);
        assert_eq!(
            resolve_text(source, &["".into(), "return".into()]),
            Some(Lines { first: 3, last: 4 })
        );
        assert_eq!(resolve_text(source, &["".into()]), None);
        assert_eq!(
            resolve_text("long wrapped row", &["long wrapped".into(), "row".into()]),
            Some(Lines::single(1))
        );
    }
}
