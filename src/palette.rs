//! Command palette: fuzzy-ranked search over multiple sources (actions, shell
//! history), with prefix-driven filters (`>` commands, `@` history, `@=` literal
//! history, `@!` failed history, `@!=` literal failed history, `@exit:101` exit code,
//! `@cwd:project` saved working directory).
//!
//! The UI lives in the `dialogs::command_palette` Relm4 component — this
//! module is the pure data + ranking layer so it can be tested independently
//! and reused by other surfaces such as the inline Ctrl-R popover.

#[path = "../vendor/history_age.rs"]
pub(crate) mod history_age;
use fuzzy_matcher::skim::SkimMatcherV2;
use fuzzy_matcher::FuzzyMatcher;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::command_history;
use crate::exit_code::ExitCodes;
use crate::keybindings::{Action, KeybindingMap};
use crate::welcome_scene::WelcomeTheme;
use crate::workflows::Workflow;

const FUZZY_SCORE_WEIGHT: i64 = 1000;

/// Which sources the palette will draw from. The mode is the *default* — the
/// user can still narrow further with a prefix in the query text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaletteMode {
    /// Everything: actions + history.
    All,
    /// Only registered actions.
    Commands,
    /// Only shell history.
    History,
    /// Case-sensitive substring of the command itself, newest first.
    LiteralHistory,
    /// Fuzzy history restricted to commands whose latest saved run failed.
    FailedHistory,
    /// Case-sensitive command text restricted to those same saved failures.
    LiteralFailedHistory,
    /// Match the latest saved run by status, working directory or both.
    FilteredHistory {
        codes: Option<ExitCodes>,
        literal: bool,
    },
    /// Never reinterpret invalid filters as a broader search.
    InvalidExitHistory,
    InvalidCwdHistory,
    InvalidAgeHistory,
    DuplicateHistoryFilter,
    /// `?` prefix: AI natural-language → shell command. The remaining text
    /// becomes the user prompt; gather returns a single "Ask AI" entry.
    Ai,
    /// `:` prefix: parameterised command templates ("workflows").
    Workflows,
}

impl PaletteMode {
    fn saved_only(self) -> bool {
        matches!(
            self,
            Self::FailedHistory | Self::LiteralFailedHistory | Self::FilteredHistory { .. }
        )
    }

    pub(crate) fn history_only(self) -> bool {
        matches!(
            self,
            Self::History
                | Self::LiteralHistory
                | Self::InvalidExitHistory
                | Self::InvalidCwdHistory
                | Self::InvalidAgeHistory
                | Self::DuplicateHistoryFilter
        ) || self.saved_only()
    }
}

/// Parsed query: a mode (possibly tightened by a prefix) and the remaining
/// text used for matching.
#[derive(Debug, Clone)]
pub(crate) struct Query {
    pub mode: PaletteMode,
    pub text: String,
    pub cwd: Option<String>,
    pub age: history_age::Window,
    pub opened_at: Option<u64>,
}

impl Query {
    fn new(mode: PaletteMode, text: &str) -> Self {
        Self {
            mode,
            text: text.trim_start().to_string(),
            cwd: None,
            age: Default::default(),
            opened_at: history_age::now_ms(),
        }
    }

    /// `>foo` forces command-only, `@foo` searches history fuzzily,
    /// `@=foo` searches commands in history literally, `@!foo` filters
    /// failed commands with the usual fuzzy matcher, `@!=foo` searches
    /// failed commands literally. `@exit:101 cwd:"my project" cargo` narrows
    /// saved history by exit code and directory in either order. Either filter
    /// can stand alone. Use `=cargo` for literal command text. `?foo` forces
    /// AI natural-language → command, `:foo` forces workflows-only. Otherwise
    /// the query inherits `default_mode`.
    pub fn parse(raw: &str, default_mode: PaletteMode) -> Self {
        let trimmed = raw.trim_start();
        if let Some(rest) = trimmed.strip_prefix('>') {
            return Self::new(PaletteMode::Commands, rest);
        }
        if let Some(rest) = trimmed.strip_prefix("@=") {
            return Self::new(PaletteMode::LiteralHistory, rest);
        }
        if let Some(rest) = trimmed.strip_prefix("@!") {
            // Only an adjacent '=' changes modes. '@! =foo' remains a fuzzy
            // query for '=foo', while '@=!foo' stays ordinary literal history.
            let (mode, rest) = match rest.strip_prefix('=') {
                Some(text) => (PaletteMode::LiteralFailedHistory, text),
                None => (PaletteMode::FailedHistory, rest),
            };
            return Self::new(mode, rest);
        }
        if let Some(rest) = trimmed.strip_prefix('@') {
            let rest = rest.trim_start();
            return Self::saved_filter(rest)
                .unwrap_or_else(|| Self::new(PaletteMode::History, rest));
        }
        if default_mode == PaletteMode::History {
            if let Some(query) = Self::saved_filter(trimmed) {
                return query;
            }
        }
        if let Some(rest) = trimmed.strip_prefix('?') {
            return Self::new(PaletteMode::Ai, rest);
        }
        if let Some(rest) = trimmed.strip_prefix(':') {
            return Self::new(PaletteMode::Workflows, rest);
        }
        Self::new(default_mode, trimmed)
    }

    pub fn parse_at(raw: &str, mode: PaletteMode, opened_at: Option<u64>) -> Self {
        let mut query = Self::parse(raw, mode);
        query.opened_at = opened_at;
        query
    }

    // Only leading, complete key:value tokens count. Stop at the first
    // command word or '='. Repeated age predicates intersect, while the
    // original status and directory predicates retain their one-field rule.
    fn saved_filter(mut text: &str) -> Option<Self> {
        let mut cwd = None;
        let mut codes = None;
        let mut age = history_age::Window::default();
        while let Some((key, rest)) = text.split_once([':', '：']) {
            if history_age::is_key(key) {
                let (value, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                if !age.add(key, value) {
                    return Some(Self::new(PaletteMode::InvalidAgeHistory, ""));
                }
                text = tail.trim_start();
            } else if key.eq_ignore_ascii_case("cwd") || key == "目录" {
                if cwd.is_some() {
                    return Some(Self::new(PaletteMode::DuplicateHistoryFilter, ""));
                }
                let Some((value, tail)) = directory_value(rest) else {
                    return Some(Self::new(PaletteMode::InvalidCwdHistory, ""));
                };
                cwd = Some(value);
                text = tail.trim_start();
            } else if key.eq_ignore_ascii_case("exit") || key == "退出码" {
                if codes.is_some() {
                    return Some(Self::new(PaletteMode::DuplicateHistoryFilter, ""));
                }
                let (value, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let Some(parsed) = ExitCodes::parse(value) else {
                    return Some(Self::new(PaletteMode::InvalidExitHistory, ""));
                };
                codes = Some(parsed);
                text = tail.trim_start();
            } else {
                break;
            }
        }
        if cwd.is_none() && codes.is_none() && !age.active() {
            return None;
        }
        let literal = text.strip_prefix('=');
        Some(Self {
            mode: PaletteMode::FilteredHistory {
                codes,
                literal: literal.is_some(),
            },
            text: literal.map(str::trim_start).unwrap_or(text).to_owned(),
            cwd: cwd.map(str::to_owned),
            age,
            opened_at: history_age::now_ms(),
        })
    }
}

// Quotes delimit the entire value. No shell expansion or backslash escapes.
// Require a separator before command text so an unfinished paste never
// silently broadens a directory search to the part before a quote.
fn directory_value(raw: &str) -> Option<(&str, &str)> {
    const QUOTES: [(char, char); 6] = [
        ('"', '"'),
        ('\'', '\''),
        ('“', '”'),
        ('‘', '’'),
        ('「', '」'),
        ('『', '』'),
    ];
    let (value, rest) = if let Some((tail, close)) = QUOTES
        .into_iter()
        .find_map(|(open, close)| raw.strip_prefix(open).map(|tail| (tail, close)))
    {
        let (value, rest) = tail.split_once(close)?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        (value, rest)
    } else {
        let (value, rest) = raw.split_once(char::is_whitespace).unwrap_or((raw, ""));
        if QUOTES
            .iter()
            .any(|&(open, close)| value.contains([open, close]))
        {
            return None;
        }
        (value, rest)
    };
    crate::review_input::validate(value).ok()?;
    Some((value, rest))
}

/// What happens when the user activates an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Accept {
    /// Dispatch a built-in action.
    Action(Action),
    SetWallpaper(WelcomeTheme),
    Unavailable,
    /// Type the command into the active pane without submitting (user can edit
    /// then press Enter). Safest default for history.
    TypeCommand(Arc<str>),
    /// Forward the natural-language query to the AI bridge. The main loop
    /// fires the request, then types the returned command into the active
    /// pane (no autosubmit — same safety stance as TypeCommand).
    AskAi(String),
    /// Run the workflow whose source path is given. Index into the workflow
    /// list isn't used because the list can be reloaded between gather and
    /// accept; the source path is stable enough to re-lookup.
    RunWorkflow(std::path::PathBuf),
}

impl Accept {
    pub(crate) fn is_available(&self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

/// One row in the palette.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Coarse priority bucket (lower = higher). Actions sit above history so
    /// "git" returns the binding for "Toggle git pane" before any past `git`
    /// invocations.
    pub tier: u8,
    /// Skim score, populated by [`gather`]. Higher = better.
    pub score: i64,
    pub label: String,
    pub sublabel: Option<String>,
    /// Right-aligned hint, e.g. the keybinding for an action or the cwd for a
    /// history entry.
    pub right: Option<String>,
    /// Extra text this entry may be *found* by but is not labelled with.
    ///
    /// Only workflows use it, for their tags. A workflow's tags were rendered
    /// into `right` and nothing else, and `right` never took part in matching,
    /// so the one field an author writes specifically to make a workflow
    /// findable was the one field the palette could not search — forge, ember
    /// and frost all match tags. Deliberately not `right` itself: for an
    /// action that field is the keybinding, and matching it would make "ctrl"
    /// return every bound action in the palette.
    pub search_extra: Option<String>,
    pub accept: Accept,
}

const HISTORY_SNAPSHOT_LIMIT: usize = 2_000;
const HISTORY_TAIL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HISTORY_RECORD_BYTES: usize = 1024 * 1024;
const MAX_PALETTE_METADATA_DISPLAY_BYTES: usize = 4 * 1024;

/// Read up to `max` newest-first records from a JSONL history file.
///
/// Non-interactive consumers such as the AI context builder can request their
/// own small bound directly. Interactive palettes should use
/// [`load_history_snapshot`] once per opening and filter that snapshot in
/// memory.
pub(crate) fn read_history(path: &Path, max: usize) -> Vec<command_history::CommandHistoryRecord> {
    read_history_checked(path, max.min(HISTORY_SNAPSHOT_LIMIT)).unwrap_or_default()
}

/// Read the bounded JSONL tail through a no-follow, nonblocking descriptor.
/// The core's reader applies the same inode checks, the same 4 MiB tail /
/// 1 MiB record / 256 KiB command budgets, and the same spoof table now;
/// this local copy remains for one deliberate policy difference: records
/// with an unsafe cwd are kept and sanitized at display time instead of
/// being dropped during the read.
fn read_history_checked(
    path: &Path,
    max: usize,
) -> std::io::Result<Vec<command_history::CommandHistoryRecord>> {
    if max == 0 {
        return Ok(Vec::new());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
    let mut file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "command history is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and only reads process state.
        if metadata.uid() != unsafe { nix::libc::geteuid() }
            || metadata.nlink() != 1
            || metadata.mode() & 0o022 != 0
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "command history has unsafe ownership, links, or write permissions",
            ));
        }
    }

    let file_len = metadata.len();
    if file_len == 0 {
        return Ok(Vec::new());
    }
    let start = file_len.saturating_sub(HISTORY_TAIL_BYTES);
    let starts_at_line_boundary = if start == 0 {
        true
    } else {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0_u8; 1];
        file.read(&mut previous)? == 1 && previous[0] == b'\n'
    };
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::with_capacity((file_len - start) as usize);
    file.take(file_len - start).read_to_end(&mut tail)?;
    let first_complete = if starts_at_line_boundary {
        0
    } else {
        let Some(newline) = tail.iter().position(|byte| *byte == b'\n') else {
            return Ok(Vec::new());
        };
        newline + 1
    };
    let Some(last_newline) = tail.iter().rposition(|byte| *byte == b'\n') else {
        return Ok(Vec::new());
    };
    if first_complete >= last_newline {
        return Ok(Vec::new());
    }

    let mut seen = HashSet::new();
    let mut records = Vec::with_capacity(max.min(256));
    for line in tail[first_complete..last_newline]
        .rsplit(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        if line.len().saturating_add(1) > MAX_HISTORY_RECORD_BYTES {
            continue;
        }
        let Ok(record) = serde_json::from_slice::<command_history::CommandHistoryRecord>(line)
        else {
            continue;
        };
        if crate::review_input::validate(&record.command).is_err()
            || !seen.insert(record.command.clone())
        {
            continue;
        }
        records.push(record);
        if records.len() == max {
            break;
        }
    }
    Ok(records)
}

/// One immutable row prepared on the history worker. Only validated, single-line
/// commands enter the snapshot. GTK callbacks and filtered rows share the same
/// bytes until the user chooses a command to insert.
#[derive(Debug)]
pub(crate) struct HistoryItem {
    command: Arc<str>,
    live: bool,
    // A live command has no status. Keep its matching saved record's
    // metadata and recency separate for outcome-filtered searches.
    saved: Option<SavedRun>,
}

#[derive(Debug)]
struct SavedRun {
    rank: usize,
    exit_code: i32,
    failed: bool,
    // Keep the original metadata from the bounded history tail. The row
    // label can be shortened to ~, sanitized, clipped or include an exit badge.
    cwd: Option<String>,
    sublabel: String,
    end_time_ms: Option<u64>,
}

impl HistoryItem {
    /// Only an insertion backed by this opening's actual snapshot is a
    /// copy target. An empty AI prompt also uses TypeCommand as a no-op.
    pub(crate) fn command_for_copy<'a>(snapshot: &[Self], accept: &'a Accept) -> Option<&'a str> {
        let Accept::TypeCommand(command) = accept else {
            return None;
        };
        snapshot
            .iter()
            .any(|item| Arc::ptr_eq(&item.command, command))
            .then_some(command)
    }

    pub(crate) fn directory_for_copy(snapshot: &[Self], accept: &Accept) -> Option<String> {
        let Accept::TypeCommand(command) = accept else {
            return None;
        };
        let row = snapshot
            .iter()
            .find(|item| Arc::ptr_eq(&item.command, command))?;
        let directory = row.saved.as_ref()?.cwd.as_deref()?;
        history_age::copyable_directory(directory).then(|| directory.to_owned())
    }

    fn new(command: &str) -> Option<Self> {
        Some(Self {
            command: crate::review_input::validate(command).ok()?.into(),
            live: true,
            saved: None,
        })
    }

    fn from_record((rank, record): (usize, command_history::CommandHistoryRecord)) -> Option<Self> {
        let mut item = Self::new(&record.command)?;
        item.live = false;
        item.attach_saved(rank, record);
        Some(item)
    }

    fn attach_saved(&mut self, rank: usize, record: command_history::CommandHistoryRecord) {
        self.saved = Some(SavedRun {
            rank,
            exit_code: record.exit_code,
            failed: crate::block_view::block_is_failure(&record.command, Some(record.exit_code)),
            sublabel: history_sublabel(&record),
            end_time_ms: record.end_time_ms,
            cwd: record.cwd,
        });
    }

    fn saved_rank(
        &self,
        mode: PaletteMode,
        age: bool,
        cwd: Option<&memchr::memmem::Finder<'_>>,
    ) -> Option<usize> {
        let saved = self.saved.as_ref()?;
        match mode {
            PaletteMode::FailedHistory | PaletteMode::LiteralFailedHistory => saved.failed,
            PaletteMode::FilteredHistory { codes, .. } => {
                if codes.is_some_and(|codes| !codes.contains(saved.exit_code)) {
                    return None;
                }
                if let Some(cwd) = cwd {
                    cwd.find(saved.cwd.as_deref()?.as_bytes())?;
                }
                codes.is_some() || cwd.is_some() || age
            }
            _ => false,
        }
        .then_some(saved.rank)
    }

    fn sublabel(&self, mode: PaletteMode) -> &str {
        if self.live && !mode.saved_only() {
            ""
        } else {
            self.saved.as_ref().map_or("", |saved| &saved.sublabel)
        }
    }
}

/// Load one newest-first history snapshot for a palette opening, preferring
/// the active Block's in-memory commands before older persisted JSONL rows.
///
/// UI components call this only from their `Toggle` path. Query changes then
/// pass the returned slice to [`gather`], keeping per-keystroke filtering free
/// of filesystem reads and JSON parsing. Closing and reopening creates a fresh
/// snapshot, so writes from this or another anvil process become visible at a
/// predictable boundary.
pub(crate) fn load_history_snapshot(
    path: Option<&Path>,
    live_commands: &[String],
    cancelled: &AtomicBool,
) -> Vec<HistoryItem> {
    let mut live = HashMap::new();
    let mut items = Vec::new();
    for command in live_commands {
        if cancelled.load(Ordering::Acquire) {
            return Vec::new();
        }
        let Some(item) = HistoryItem::new(command) else {
            continue;
        };
        if let std::collections::hash_map::Entry::Vacant(slot) =
            live.entry(Arc::clone(&item.command))
        {
            slot.insert(items.len());
            items.push(item);
            if items.len() == HISTORY_SNAPSHOT_LIMIT {
                break;
            }
        }
    }
    let Some(path) = path else { return items };
    // Closing or changing paths can invalidate an admitted worker before
    // it starts I/O. Never wait for an already-running read on the UI thread.
    if cancelled.load(Ordering::Acquire) {
        return Vec::new();
    }
    // Read the bounded tail even for a full live pane. read_history already
    // keeps only the newest saved record per command, so an older failure
    // cannot override a later success, interruption or suspension.
    for (rank, record) in read_history(path, HISTORY_SNAPSHOT_LIMIT)
        .into_iter()
        .enumerate()
    {
        if cancelled.load(Ordering::Acquire) {
            return Vec::new();
        }
        if let Some(&index) = live.get(record.command.as_str()) {
            items[index].attach_saved(rank, record);
        } else if items.len() < HISTORY_SNAPSHOT_LIMIT {
            if let Some(item) = HistoryItem::from_record((rank, record)) {
                items.push(item);
            }
        }
    }
    items
}

// Only complete phrases promote an existing command. Name the visible
// split layout, since toolkit axis names differ across the terminal family.
fn chinese_terminal_action(query: &str) -> Option<Action> {
    if query.is_ascii() {
        return None;
    }
    let text = query.replace([' ', '　'], "");
    match text.as_str() {
        "复制当前目录" | "复制工作目录" | "复制目录" => {
            Some(Action::CopyCurrentDirectory)
        }
        "切换壁纸" => Some(Action::ToggleWorkspaceWallpaper),
        "显示壁纸" => Some(Action::ShowWorkspaceWallpaper),
        "隐藏壁纸" => Some(Action::HideWorkspaceWallpaper),
        "切换壁纸动画" | "壁纸动画" => Some(Action::ToggleWallpaperAnimation),
        "下一张壁纸" | "下一个壁纸" => Some(Action::NextWallpaper),
        "上一张壁纸" | "上一个壁纸" => Some(Action::PreviousWallpaper),
        "快速选择" | "快速提取" | "提取路径" | "复制路径" => {
            Some(Action::QuickSelect)
        }
        "查找文本" | "查找终端" | "搜索终端" | "终端查找" | "终端搜索" => {
            Some(Action::ToggleSearch)
        }
        "跨块搜索" | "跨块查找" | "搜索命令块" | "查找命令块" => {
            Some(Action::CrossBlockSearch)
        }
        "命令历史" | "历史命令" | "搜索命令历史" | "查找历史命令" => {
            Some(Action::OpenHistoryPalette)
        }
        "新建标签" | "新建标签页" | "新标签页" => Some(Action::NewTab),
        "上一个标签" | "上一个标签页" | "上一标签页" => Some(Action::PrevTab),
        "下一个标签" | "下一个标签页" | "下一标签页" => Some(Action::NextTab),
        "最近标签" | "最近标签页" | "切回标签页" => Some(Action::SwitchToLastUsedTab),
        "左右分屏" | "左右拆分" | "左右分栏" => Some(Action::SplitHorizontal),
        "上下分屏" | "上下拆分" | "上下分栏" => Some(Action::SplitVertical),
        "缩放窗格" | "缩放分屏" | "最大化窗格" => Some(Action::TogglePaneZoom),
        "放大字体" | "增大字号" | "字体放大" => Some(Action::FontIncrease),
        "缩小字体" | "减小字号" | "字体缩小" => Some(Action::FontDecrease),
        "重置字体" | "重置字号" | "恢复字号" => Some(Action::FontReset),
        "设置" | "打开设置" | "终端设置" => Some(Action::ToggleSettings),
        _ => None,
    }
}

// Recognize complete action names independently of the word order in a
// translated label or description. Select existing actions only. Never treat
// arbitrary arguments, session IDs or prompts as a request to launch.
fn preferred_agent_action(query: &str) -> Option<Action> {
    if query.chars().any(char::is_control) {
        return None;
    }
    let lower = query.to_ascii_lowercase();
    // A Chinese verb can touch either end of the product name. Move only
    // one verb to the front so the exact grammar still rejects extra words.
    let text = lower.trim_matches(' ');
    let (verb, rest) = [
        ("打开", "open"),
        ("新建", "new"),
        ("恢复", "resume"),
        ("继续", "resume"),
    ]
    .into_iter()
    .find_map(|(word, verb)| {
        text.strip_prefix(word)
            .or_else(|| text.strip_suffix(word))
            .map(|rest| (Some(verb), rest))
    })
    .unwrap_or((None, text));
    let mut words = verb.into_iter().chain(rest.split_ascii_whitespace());
    let first = words.next()?;
    let second = words.next().unwrap_or("");
    let third = words.next();
    if words.next().is_some() {
        return None;
    }
    let (provider, verb) = match (first, second, third) {
        ("codex", "resume", Some("--last")) => return Some(Action::ResumeCodexCli),
        ("codex", "ide", None) | ("open", "codex", Some("ide")) => {
            return Some(Action::OpenCodexIde)
        }
        ("new" | "open" | "resume" | "continue", provider, None | Some("cli")) => (provider, first),
        (provider, "cli", verb) => (provider, verb.unwrap_or("")),
        (provider, verb, None) => (provider, verb),
        _ => return None,
    };
    match (provider, verb) {
        ("codex", "" | "sidebar") => Some(Action::OpenCodexSessions),
        ("codex", "new" | "open") => Some(Action::OpenCodexCli),
        ("codex", "resume" | "continue" | "--last") => Some(Action::ResumeCodexCli),
        ("agy" | "antigravity", "" | "new" | "open") => Some(Action::OpenAgyCli),
        ("agy" | "antigravity", "resume" | "continue" | "--continue") => Some(Action::ResumeAgyCli),
        _ => None,
    }
}

/// Wallpaper requests are scoped to built-in commands. Unknown prefixed
/// names return an inert row and cannot fall through to shell history or AI.
fn wallpaper_entries(query: &str, kbmap: &KeybindingMap, limit: usize) -> Option<Vec<Entry>> {
    let action = WelcomeTheme::visibility_query(query)
        .map(|show| {
            if show {
                Action::ShowWorkspaceWallpaper
            } else {
                Action::HideWorkspaceWallpaper
            }
        })
        .or_else(|| {
            let (field, value) = query.trim().split_once([':', '：'])?;
            if !(field.eq_ignore_ascii_case("wallpaper") || field == "壁纸") {
                return None;
            }
            match value.trim().to_ascii_lowercase().as_str() {
                "toggle" => Some(Action::ToggleWorkspaceWallpaper),
                "motion" => Some(Action::ToggleWallpaperAnimation),
                "next" => Some(Action::NextWallpaper),
                "previous" => Some(Action::PreviousWallpaper),
                _ => None,
            }
        });
    if let Some(action) = action {
        let binding = kbmap.binding_display(&action);
        return Some(vec![Entry {
            tier: 0,
            score: i64::MAX,
            label: action.name().into(),
            sublabel: None,
            right: (!binding.is_empty()).then_some(binding),
            search_extra: None,
            accept: Accept::Action(action),
        }]);
    }
    let needle = WelcomeTheme::palette_query(query)?;
    let exact = WelcomeTheme::from_name(needle);
    let mut themes: Vec<_> = WelcomeTheme::ALL
        .into_iter()
        .filter(|theme| theme.matches_query(needle))
        .collect();
    themes.sort_by_key(|theme| Some(*theme) != exact);
    let mut entries: Vec<_> = themes
        .into_iter()
        .take(limit)
        .map(|theme| Entry {
            tier: 0,
            score: i64::MAX,
            label: theme.command_label().into(),
            sublabel: Some(theme.command_id().into()),
            right: None,
            search_extra: None,
            accept: Accept::SetWallpaper(theme),
        })
        .collect();
    if entries.is_empty() {
        entries.push(Entry {
            tier: 0,
            score: 0,
            label: "No wallpaper matches".into(),
            sublabel: Some("Use wallpaper: to list all 12 wallpapers".into()),
            right: None,
            search_extra: None,
            accept: Accept::Unavailable,
        });
    }
    Some(entries)
}

pub(crate) fn mark_current_wallpaper(entries: &mut [Entry], current: WelcomeTheme) {
    for entry in entries {
        if let Accept::SetWallpaper(theme) = entry.accept {
            entry.right = (theme == current).then(|| "Current".into());
        }
    }
}

/// Run the query against all enabled sources, score, sort, and return up to
/// `limit` entries. This function is deliberately pure with respect to history
/// storage: callers supply the snapshot captured when their UI opened.
pub(crate) fn gather(
    query: &Query,
    kbmap: &KeybindingMap,
    history: &[HistoryItem],
    workflows: &[Workflow],
    limit: usize,
) -> Vec<Entry> {
    if limit == 0
        || matches!(
            query.mode,
            PaletteMode::InvalidExitHistory
                | PaletteMode::InvalidCwdHistory
                | PaletteMode::InvalidAgeHistory
                | PaletteMode::DuplicateHistoryFilter
        )
    {
        return Vec::new();
    }
    if matches!(query.mode, PaletteMode::All | PaletteMode::Commands) {
        if let Some(entries) = wallpaper_entries(&query.text, kbmap, limit) {
            return entries;
        }
    }
    let cwd = query
        .cwd
        .as_deref()
        .map(|value| memchr::memmem::Finder::new(value.as_bytes()));
    let saved_only = query.mode.saved_only();
    if matches!(
        query.mode,
        PaletteMode::LiteralHistory
            | PaletteMode::LiteralFailedHistory
            | PaletteMode::FilteredHistory { literal: true, .. }
    ) {
        if query.text.is_empty() {
            return Vec::new();
        }
        let finder = memchr::memmem::Finder::new(query.text.as_bytes());
        let bound = if saved_only {
            HISTORY_SNAPSHOT_LIMIT
        } else {
            history.len()
        };
        let literal_hit = |(rank, item): (usize, &HistoryItem)| {
            if !query.age.matches(
                query.opened_at,
                item.saved.as_ref().and_then(|run| run.end_time_ms),
            ) {
                return None;
            }
            let offset = finder.find(item.command.as_bytes())?;
            Some(history_entry_at(
                item,
                (bound - rank) as i64,
                offset,
                query.mode,
                query.opened_at,
            ))
        };
        if saved_only {
            // A live duplicate may be first in the merged snapshot but last
            // in saved history. Restore saved order before applying the limit.
            let mut saved = history
                .iter()
                .filter_map(|item| {
                    Some((
                        item.saved_rank(query.mode, query.age.active(), cwd.as_ref())?,
                        item,
                    ))
                })
                .collect::<Vec<_>>();
            saved.sort_unstable_by_key(|&(rank, _)| rank);
            return saved
                .into_iter()
                .filter_map(literal_hit)
                .take(limit)
                .collect();
        }
        // Ordinary literal history is already newest first in the snapshot.
        return history
            .iter()
            .enumerate()
            .filter_map(literal_hit)
            .take(limit)
            .collect();
    }
    // Skim's score-only matrix has two rows regardless of query length.
    // Scale its column limit by the query too, bounding quadratic scoring work
    // while its linear fallback still finds matches in the complete command.
    let max_columns = (64 * 1024 / query.text.len().max(1)).max(1);
    let matcher = SkimMatcherV2::default()
        .smart_case()
        .element_limit(max_columns * 2);
    let mut out: Vec<Entry> = Vec::new();

    if matches!(query.mode, PaletteMode::All | PaletteMode::Commands) {
        let preferred =
            chinese_terminal_action(&query.text).or_else(|| preferred_agent_action(&query.text));
        for (action, binding) in kbmap.all_bound_actions() {
            // Launch only from a search. Skim gives the shorter launch label a
            // one-point edge for "codex cli". Prefer browsing on near ties.
            let launch = matches!(
                action,
                Action::OpenCodexCli
                    | Action::OpenAgyCli
                    | Action::ResumeCodexCli
                    | Action::ResumeAgyCli
            );
            if launch && query.text.is_empty() {
                continue;
            }
            let label = action.name().to_string();
            let mut entry = Entry {
                tier: 0,
                score: if launch { -2 * FUZZY_SCORE_WEIGHT } else { 0 },
                label,
                sublabel: match action {
                    Action::OpenCodexSessions => {
                        Some("Codex sidebar · Search without starting a session".into())
                    }
                    Action::OpenCodexIde => {
                        Some("Choose a local project before starting a conversation".into())
                    }
                    Action::OpenCodexCli => {
                        Some("Start a new session in the active local directory".into())
                    }
                    Action::ResumeCodexCli => {
                        Some("Latest conversation · codex resume --last".into())
                    }
                    Action::ResumeAgyCli => Some("Latest conversation · agy --continue".into()),
                    Action::OpenAgyCli => {
                        Some("Start Antigravity in the active local directory".into())
                    }
                    _ => None,
                },
                right: if binding.is_empty() {
                    None
                } else {
                    Some(binding)
                },
                search_extra: None,
                accept: Accept::Action(action),
            };
            if preferred == Some(action) {
                entry.score = i64::MAX;
                out.push(entry);
            } else {
                push_if_match(&matcher, &query.text, entry, &mut out);
            }
        }
    }

    if matches!(query.mode, PaletteMode::All | PaletteMode::Workflows) {
        for wf in workflows {
            let Some(path) = wf.source_path.clone() else {
                continue;
            };
            // Two derivations of the same list, deliberately independent. A
            // tag may contain interior spaces — core's `validate_display_field`
            // rejects only empty, oversized, control and bidi text — so
            // rebuilding the comma-separated label out of the space-joined
            // search text would split `big deploy` into two tags the author
            // never wrote. The label keeps commas because a reader has to see
            // where one tag ends; the search text keeps spaces because that is
            // what the fuzzy matcher treats as a word boundary.
            let right = Some(format!(":{}", wf.tags.join(",")));
            let search_extra = (!wf.tags.is_empty()).then(|| wf.tags.join(" "));
            let sublabel = if wf.description.is_empty() {
                Some(wf.command.clone())
            } else {
                Some(wf.description.clone())
            };
            let entry = Entry {
                tier: 1,
                score: 0,
                label: format!("⚙ {}", wf.name),
                sublabel,
                right,
                search_extra,
                accept: Accept::RunWorkflow(path),
            };
            push_if_match(&matcher, &query.text, entry, &mut out);
        }
    }

    if matches!(query.mode, PaletteMode::Ai) {
        // Single synthetic entry: activating it kicks off the AI request.
        // We surface the raw user text in the label so they can see exactly
        // what's being sent. Empty query → harmless no-op entry that just
        // explains the prefix.
        let (label, sublabel, accept) = if query.text.trim().is_empty() {
            (
                "Type a natural-language request after ?".to_string(),
                Some("e.g. ? find files modified today".to_string()),
                Accept::TypeCommand("".into()),
            )
        } else {
            let display_query = crate::review_input::safe_inline_display(
                &query.text,
                MAX_PALETTE_METADATA_DISPLAY_BYTES,
            );
            (
                format!("Ask AI: {display_query}"),
                Some("Generates a shell command (review before running)".to_string()),
                Accept::AskAi(query.text.clone()),
            )
        };
        out.push(Entry {
            tier: 0,
            score: i64::MAX,
            label,
            sublabel,
            right: Some("?".to_string()),
            search_extra: None,
            accept,
        });
        out.truncate(limit);
        return out;
    }

    // History is always the last tier. Only build rows that can still fit.
    out.sort_by(|a, b| a.tier.cmp(&b.tier).then(b.score.cmp(&a.score)));
    out.truncate(limit);
    if out.len() < limit && (query.mode == PaletteMode::All || query.mode.history_only()) {
        let remaining = limit - out.len();
        let mut hits = Vec::new();
        for (index, item) in history.iter().enumerate() {
            if !query.age.matches(
                query.opened_at,
                item.saved.as_ref().and_then(|run| run.end_time_ms),
            ) {
                continue;
            }
            let recency = if saved_only {
                let Some(rank) = item.saved_rank(query.mode, query.age.active(), cwd.as_ref())
                else {
                    continue;
                };
                (HISTORY_SNAPSHOT_LIMIT - rank) as i64
            } else {
                (history.len() - index) as i64
            };
            // A full command can be 256 KiB. Score by reference, keeping the
            // full string available even when the displayed label is clipped.
            let Some(score) = fuzzy_score(
                &matcher,
                &query.text,
                &item.command,
                // A directory filter already matched the folder. The
                // remaining command query must not hit it a second time.
                cwd.is_none().then(|| item.sublabel(query.mode)),
            ) else {
                continue;
            };
            hits.push((score + recency, index));
            if !saved_only && query.text.is_empty() && hits.len() == remaining {
                break; // Only regular history follows the merged snapshot order.
            }
        }
        if saved_only || !query.text.is_empty() {
            // Partition first so only visible rows need sorting. The snapshot
            // index breaks equal scores in the same order as the stable sort.
            let order = |&(score, index): &(i64, usize)| (std::cmp::Reverse(score), index);
            if hits.len() > remaining {
                hits.select_nth_unstable_by_key(remaining, order);
                hits.truncate(remaining);
            }
            hits.sort_unstable_by_key(order);
        }
        out.extend(hits.into_iter().map(|(score, index)| {
            history_entry_at(&history[index], score, 0, query.mode, query.opened_at)
        }));
    }
    out
}

#[cfg(test)]
fn history_entry(item: &HistoryItem, score: i64, match_start: usize, mode: PaletteMode) -> Entry {
    history_entry_at(item, score, match_start, mode, None)
}

fn history_entry_at(
    item: &HistoryItem,
    score: i64,
    match_start: usize,
    mode: PaletteMode,
    opened_at: Option<u64>,
) -> Entry {
    // HistoryItem has already rejected controls and invisible formatting.
    // Keep the executable visible when a literal hit is far down the line.
    let command = &item.command;
    let mut label = String::with_capacity(command.len().min(MAX_PALETTE_METADATA_DISPLAY_BYTES));
    let tail = if command.len() > MAX_PALETTE_METADATA_DISPLAY_BYTES && match_start > 96 {
        label.push_str(&command[..command.floor_char_boundary(24)]);
        label.push_str(" … ");
        &command[command.ceil_char_boundary(match_start - 24)..]
    } else {
        command.as_ref()
    };
    let remaining = MAX_PALETTE_METADATA_DISPLAY_BYTES - label.len();
    if tail.len() <= remaining {
        label.push_str(tail);
    } else {
        label.push_str(&tail[..tail.floor_char_boundary(remaining - '…'.len_utf8())]);
        label.push('…');
    }
    let sublabel = item.sublabel(mode);
    // Success usually has no badge. Make a requested zero explicit too.
    let sublabel = if matches!(mode, PaletteMode::FilteredHistory { codes: Some(_), .. })
        && item
            .saved
            .as_ref()
            .is_some_and(|saved| saved.exit_code == 0)
    {
        if sublabel.is_empty() {
            "exit 0".to_string()
        } else {
            crate::review_input::safe_inline_display(
                &format!("exit 0  · {sublabel}"),
                MAX_PALETTE_METADATA_DISPLAY_BYTES,
            )
        }
    } else {
        sublabel.to_string()
    };
    let sublabel = match history_age::age_label(
        opened_at,
        item.saved.as_ref().and_then(|run| run.end_time_ms),
    ) {
        Some(age) if sublabel.is_empty() => age,
        Some(age) => format!("{sublabel} · {age}"),
        None => sublabel,
    };
    Entry {
        tier: 2,
        score,
        label,
        sublabel: Some(sublabel),
        right: None,
        search_extra: None,
        accept: Accept::TypeCommand(Arc::clone(&item.command)),
    }
}

fn push_if_match(matcher: &SkimMatcherV2, needle: &str, mut e: Entry, out: &mut Vec<Entry>) {
    let extra = [e.sublabel.as_deref(), e.search_extra.as_deref()]
        .into_iter()
        .flatten();
    if let Some(score) = fuzzy_score(matcher, needle, &e.label, extra) {
        e.score += score;
        out.push(e);
    }
}

/// A match in the working directory, description or tags has half weight.
/// Keybinding hints are deliberately excluded.
fn fuzzy_score<'a>(
    matcher: &SkimMatcherV2,
    needle: &str,
    primary: &str,
    extra: impl IntoIterator<Item = &'a str>,
) -> Option<i64> {
    if needle.is_empty() {
        return Some(0);
    }
    let secondary = extra
        .into_iter()
        .filter_map(|text| matcher.fuzzy_match(text, needle))
        .max();
    matcher
        .fuzzy_match(primary, needle)
        .into_iter()
        .chain(secondary.map(|score| score / 2))
        .max()
        .map(|score| score.saturating_mul(FUZZY_SCORE_WEIGHT))
}

fn history_sublabel(item: &command_history::CommandHistoryRecord) -> String {
    let cwd = shorten_path(item.cwd.as_deref().unwrap_or_default());
    // Reserve the badge before clipping a long folder. In a list of exit
    // codes the reader needs to distinguish which outcome each row reports.
    let suffix = if item.exit_code != 0 {
        format!("  · exit {}", item.exit_code)
    } else {
        String::new()
    };
    let mut text = crate::review_input::safe_inline_display(
        &cwd,
        MAX_PALETTE_METADATA_DISPLAY_BYTES - suffix.len(),
    );
    text.push_str(&suffix);
    text
}

fn shorten_path(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    if let Ok(home) = std::env::var("HOME") {
        if p == home {
            return "~".to_string();
        }
        if let Some(rest) = p.strip_prefix(&home).filter(|rest| rest.starts_with('/')) {
            return format!("~{rest}");
        }
    }
    p.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_snapshot(path: Option<&Path>, live: &[String]) -> Vec<HistoryItem> {
        load_history_snapshot(path, live, &AtomicBool::new(false))
    }

    #[test]
    fn wallpaper_names_stay_in_command_modes_and_preserve_the_gallery() {
        let keys = KeybindingMap::from_defaults();
        for mode in [PaletteMode::All, PaletteMode::Commands] {
            for text in ["wallpaper:", "壁纸："] {
                let mut rows = gather(&Query::parse(text, mode), &keys, &[], &[], 40);
                assert_eq!(rows.len(), WelcomeTheme::ALL.len());
                for (row, theme) in rows.iter().zip(WelcomeTheme::ALL) {
                    assert_eq!(row.accept, Accept::SetWallpaper(theme));
                    assert_eq!(row.label, theme.command_label());
                }
                mark_current_wallpaper(&mut rows, WelcomeTheme::Aurora);
                assert_eq!(
                    rows.iter()
                        .filter(|row| row.right.as_deref() == Some("Current"))
                        .count(),
                    1
                );
                assert_eq!(
                    rows.iter()
                        .find(|row| row.right.as_deref() == Some("Current"))
                        .unwrap()
                        .accept,
                    Accept::SetWallpaper(WelcomeTheme::Aurora)
                );
            }
            for theme in WelcomeTheme::ALL {
                for text in [
                    theme.as_str().to_uppercase(),
                    format!("wallpaper:{}", theme.as_str()),
                    format!("壁纸：{}", theme.chinese_name()),
                    theme.chinese_name().into(),
                ] {
                    let rows = gather(&Query::parse(&text, mode), &keys, &[], &[], 40);
                    assert_eq!(rows[0].accept, Accept::SetWallpaper(theme), "{text}");
                }
            }
        }
        for raw in ["wallpaper:not-a-scene", "壁纸：不存在的场景"] {
            let rows = gather(&Query::parse(raw, PaletteMode::All), &keys, &[], &[], 40);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].accept, Accept::Unavailable);
            assert!(!rows[0].accept.is_available());
        }
        assert!(gather(
            &Query::parse("wallpaper:", PaletteMode::All),
            &keys,
            &[],
            &[],
            0
        )
        .is_empty());
        for raw in ["@wallpaper:aurora", ":wallpaper:aurora"] {
            assert!(
                !gather(&Query::parse(raw, PaletteMode::All), &keys, &[], &[], 40)
                    .iter()
                    .any(|row| matches!(row.accept, Accept::SetWallpaper(_)))
            );
        }
        let ai = gather(
            &Query::parse("?wallpaper:aurora", PaletteMode::All),
            &keys,
            &[],
            &[],
            40,
        );
        assert!(ai
            .iter()
            .any(|row| matches!(&row.accept,Accept::AskAi(value) if value=="wallpaper:aurora")));
    }

    #[test]
    fn wallpaper_visibility_is_explicit_and_reserved_operations_keep_their_actions() {
        let keys = KeybindingMap::from_defaults();
        for (text, action) in [
            ("wallpaper:show", Action::ShowWorkspaceWallpaper),
            ("Show wallpaper", Action::ShowWorkspaceWallpaper),
            ("显示壁纸", Action::ShowWorkspaceWallpaper),
            ("wallpaper:hide", Action::HideWorkspaceWallpaper),
            ("Hide wallpaper", Action::HideWorkspaceWallpaper),
            ("隐藏壁纸", Action::HideWorkspaceWallpaper),
            ("wallpaper:toggle", Action::ToggleWorkspaceWallpaper),
            ("wallpaper:motion", Action::ToggleWallpaperAnimation),
            ("wallpaper:next", Action::NextWallpaper),
            ("wallpaper:previous", Action::PreviousWallpaper),
        ] {
            let rows = gather(&Query::parse(text, PaletteMode::All), &keys, &[], &[], 40);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].accept, Accept::Action(action), "{text}");
        }
        for action in [
            Action::ShowWorkspaceWallpaper,
            Action::HideWorkspaceWallpaper,
        ] {
            assert!(keys.binding_display(&action).is_empty());
            assert_eq!(
                Action::from_config_key(action.config_key().unwrap()),
                Some(action)
            );
            assert!(!action.available_in_safe_mode());
        }
    }

    #[test]
    fn age_filters_use_the_opening_clock_and_saved_metadata_without_changing_copy_targets() {
        let now = 10 * 86_400_000;
        let make = |command: &str, ended_at| {
            HistoryItem::from_record((
                0,
                command_history::CommandHistoryRecord {
                    command: command.into(),
                    cwd: Some("/work/项目 folder".into()),
                    exit_code: 1,
                    end_time_ms: ended_at,
                },
            ))
            .unwrap()
        };
        let rows = vec![
            make("recent", Some(now - 3_600_000)),
            make("week", Some(now - 7 * 86_400_000)),
            make("unknown", None),
            make("future", Some(now + 1)),
        ];
        let map = KeybindingMap::from_defaults();
        for (query, expected) in [
            ("@within:24h", vec!["recent"]),
            ("@近：8天 older:1d", vec!["week"]),
            ("@within:2d within:24h exit:1", vec!["recent"]),
        ] {
            let query = Query::parse_at(query, PaletteMode::All, Some(now));
            let matches = gather(&query, &map, &rows, &[], 20);
            let values: Vec<_> = matches
                .iter()
                .filter_map(|row| HistoryItem::command_for_copy(&rows, &row.accept))
                .collect();
            assert_eq!(values, expected);
            let directory = HistoryItem::directory_for_copy(&rows, &matches[0].accept);
            assert_eq!(directory.as_deref(), Some("/work/项目 folder"));
            assert!(matches[0]
                .sublabel
                .as_deref()
                .is_some_and(|detail| detail.contains('·')));
        }
        for input in [
            "@within:",
            "@older:0d",
            "@within:1q",
            "@-within:1d",
            "@within:1dgarbage",
        ] {
            let query = Query::parse_at(input, PaletteMode::All, Some(now));
            assert_eq!(query.mode, PaletteMode::InvalidAgeHistory, "{input}");
            assert!(gather(&query, &map, &rows, &[], 20).is_empty());
        }
        let query = Query::parse_at("@=within:", PaletteMode::All, Some(now));
        assert_eq!(query.text, "within:");
        let stale = Accept::TypeCommand(Arc::from("recent"));
        assert_eq!(HistoryItem::directory_for_copy(&rows, &stale), None);
    }

    #[test]
    fn workspace_actions_are_discoverable_without_reserving_terminal_keys() {
        let map = KeybindingMap::from_defaults();
        for (query, action) in [
            ("复制当前目录", Action::CopyCurrentDirectory),
            ("复制工作目录", Action::CopyCurrentDirectory),
            ("切换壁纸", Action::ToggleWorkspaceWallpaper),
            ("切换壁纸动画", Action::ToggleWallpaperAnimation),
            ("壁纸动画", Action::ToggleWallpaperAnimation),
            ("下一张壁纸", Action::NextWallpaper),
            ("上一张壁纸", Action::PreviousWallpaper),
        ] {
            assert_eq!(chinese_terminal_action(query), Some(action));
            for query in [query, action.name()] {
                let results = gather(&Query::parse(query, PaletteMode::All), &map, &[], &[], 12);
                assert_eq!(
                    results.first().map(|entry| &entry.accept),
                    Some(&Accept::Action(action)),
                    "{query}"
                );
            }
            assert!(map.binding_display(&action).is_empty());
            assert_eq!(
                Action::from_config_key(action.config_key().unwrap()),
                Some(action)
            );
        }
    }

    #[test]
    fn codex_cli_command_filters_without_launching() {
        let action = Action::OpenCodexSessions;
        assert_eq!(Action::from_config_key("open_codex_sessions"), Some(action));
        for text in ["codex", "codex cli", "codex sidebar", ">Codex CLI", "Codex"] {
            let results = gather(
                &Query::parse(text, PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &[],
                &[],
                12,
            );
            assert_eq!(
                results.first().map(|entry| &entry.accept),
                Some(&Accept::Action(action))
            );
        }
    }

    #[test]
    fn codex_ide_opens_the_project_chooser_separately_from_cli_search() {
        let action = Action::OpenCodexIde;
        assert_eq!(Action::from_config_key("open_codex_ide"), Some(action));
        let defaults = KeybindingMap::from_defaults();
        assert!(defaults.binding_display(&action).is_empty());
        for text in ["codex ide", ">Codex IDE"] {
            let entries = gather(
                &Query::parse(text, PaletteMode::All),
                &defaults,
                &[],
                &[],
                12,
            );
            assert_eq!(
                entries.first().map(|entry| &entry.accept),
                Some(&Accept::Action(action))
            );
        }
    }

    #[test]
    fn chinese_terminal_phrases_select_existing_actions_by_layout() {
        let defaults = KeybindingMap::from_defaults();
        for (text, action) in [
            ("快速提取", Action::QuickSelect),
            ("查找文本", Action::ToggleSearch),
            ("跨块 搜索", Action::CrossBlockSearch),
            ("命令历史", Action::OpenHistoryPalette),
            ("新建标签页", Action::NewTab),
            ("上一个标签页", Action::PrevTab),
            ("下一个标签", Action::NextTab),
            ("最近标签", Action::SwitchToLastUsedTab),
            ("左右分屏", Action::SplitHorizontal),
            ("上下　分屏", Action::SplitVertical),
            ("缩放窗格", Action::TogglePaneZoom),
            ("放大字体", Action::FontIncrease),
            ("减小字号", Action::FontDecrease),
            ("重置字号", Action::FontReset),
            ("打开设置", Action::ToggleSettings),
            ("> 快速选择", Action::QuickSelect),
        ] {
            let entries = gather(
                &Query::parse(text, PaletteMode::All),
                &defaults,
                &[],
                &[],
                1,
            );
            assert_eq!(
                entries.first().map(|e| &e.accept),
                Some(&Accept::Action(action)),
                "{text}"
            );
        }
        for raw in ["@左右分屏", ":左右分屏", "?左右分屏"] {
            let entries = gather(&Query::parse(raw, PaletteMode::All), &defaults, &[], &[], 8);
            assert!(!entries
                .iter()
                .any(|e| matches!(e.accept, Accept::Action(_))));
        }
        for text in [
            "分屏",
            "左右分屏 1",
            "打开设置项",
            "查找\n文本",
            "跨块\u{200B}搜索",
            "关闭标签页",
            "?快速提取",
            "@快速提取",
            ":快速提取",
        ] {
            assert_eq!(chinese_terminal_action(text), None, "{text:?}");
        }
    }

    #[test]
    fn agent_queries_prefer_the_requested_action_in_either_word_order() {
        let defaults = KeybindingMap::from_defaults();
        for (text, action) in [
            ("新建Codex CLI", Action::OpenCodexCli),
            ("恢复 Codex", Action::ResumeCodexCli),
            ("打开 AGY", Action::OpenAgyCli),
            ("继续Antigravity CLI", Action::ResumeAgyCli),
            ("打开Codex IDE", Action::OpenCodexIde),
            ("Codex CLI新建", Action::OpenCodexCli),
            ("AGY 打开", Action::OpenAgyCli),
            ("Codex继续", Action::ResumeCodexCli),
            ("Antigravity CLI 恢复", Action::ResumeAgyCli),
            ("Codex IDE打开", Action::OpenCodexIde),
            ("continue codex", Action::ResumeCodexCli),
            ("codex cli continue", Action::ResumeCodexCli),
            ("new codex", Action::OpenCodexCli),
            (">Codex  Open", Action::OpenCodexCli),
            ("codex cli resume", Action::ResumeCodexCli),
            ("codex resume --last", Action::ResumeCodexCli),
            ("codex --last", Action::ResumeCodexCli),
            ("agy resume", Action::ResumeAgyCli),
            ("agy --continue", Action::ResumeAgyCli),
            ("continue Antigravity", Action::ResumeAgyCli),
            ("Open Antigravity CLI", Action::OpenAgyCli),
            ("new agy", Action::OpenAgyCli),
            ("codex cli", Action::OpenCodexSessions),
            ("open codex ide", Action::OpenCodexIde),
        ] {
            let entries = gather(
                &Query::parse(text, PaletteMode::All),
                &defaults,
                &[],
                &[],
                1,
            );
            assert_eq!(
                entries.first().map(|e| &e.accept),
                Some(&Accept::Action(action)),
                "{text}"
            );
        }
    }

    #[test]
    fn exact_agent_queries_never_infer_arguments_or_override_other_sources() {
        for text in [
            "新建",
            "新建Codex继续",
            "Codex IDE恢复",
            "Codex --continue",
            "agy --continue打开",
            "Codex\n新建",
            "Codex CLI 新建 项目",
            "打开 Codex IDE extra",
            "继续 agy --continue",
            "恢复codex 项目",
            "恢复\ncodex",
            "codex resume uuid",
            "codex resume --last prompt",
            "agy --continue extra",
            "new\ncodex",
            "codex\u{202e} ide",
            "resume c",
            "codex ide new",
        ] {
            assert_eq!(preferred_agent_action(text), None, "{text:?}");
        }
        let defaults = KeybindingMap::from_defaults();
        for prefix in ["@", "?", ":"] {
            let q = Query::parse(&format!("{prefix}new codex"), PaletteMode::All);
            let entries = gather(&q, &defaults, &[], &[], 12);
            assert!(!entries
                .iter()
                .any(|e| matches!(e.accept, Accept::Action(_))));
        }
    }

    #[test]
    fn native_cli_launch_is_explicit_chordless_and_separate_from_browsing() {
        let defaults = KeybindingMap::from_defaults();
        for (action, key, queries) in [
            (
                Action::OpenCodexCli,
                "open_codex_cli",
                ["open codex", "open codex cli"],
            ),
            (Action::OpenAgyCli, "open_agy_cli", ["agy", "antigravity"]),
            (
                Action::ResumeCodexCli,
                "resume_codex_cli",
                ["resume codex", "resume codex cli"],
            ),
            (
                Action::ResumeAgyCli,
                "resume_agy_cli",
                ["resume agy", "resume agy cli"],
            ),
        ] {
            assert_eq!(Action::from_config_key(key), Some(action));
            assert!(defaults.binding_display(&action).is_empty());
            assert!(!action.available_in_safe_mode());
            for text in [action.name(), queries[0], queries[1]] {
                let entries = gather(
                    &Query::parse(text, PaletteMode::All),
                    &defaults,
                    &[],
                    &[],
                    12,
                );
                assert_eq!(entries[0].accept, Accept::Action(action));
            }
            for text in ["", "> "] {
                let entries = gather(
                    &Query::parse(text, PaletteMode::All),
                    &defaults,
                    &[],
                    &[],
                    256,
                );
                assert!(!entries
                    .iter()
                    .any(|entry| entry.accept == Accept::Action(action)));
            }
        }
    }

    #[test]
    fn new_tab_mode_palette_contract() {
        use crate::config::TerminalMode;
        let defaults = KeybindingMap::from_defaults();
        for (action, label, mode) in [
            (Action::NewShellTab, "New Shell tab", TerminalMode::Vte),
            (Action::NewBlockTab, "New Block tab", TerminalMode::Block),
            (
                Action::NewUnifiedTab,
                "New Unified tab",
                TerminalMode::Unified,
            ),
            (Action::NewChatTab, "New Chat tab", TerminalMode::Chat),
        ] {
            assert_eq!(action.name(), label);
            assert_eq!(action.new_tab_mode(), Some(mode));
            assert!(!action.available_in_safe_mode());
            for query in [label.to_string(), format!("> {label}")] {
                let entries = gather(
                    &Query::parse(&query, PaletteMode::All),
                    &defaults,
                    &[],
                    &[],
                    100,
                );
                assert!(
                    matches!(entries.first().map(|entry| &entry.accept), Some(Accept::Action(found)) if *found == action)
                );
            }
        }
        assert_eq!(Action::NewTab.new_tab_mode(), None);
        assert!(Action::NewTab.available_in_safe_mode());
    }

    #[test]
    fn prefix_overrides_default_mode() {
        let q = Query::parse(">tab", PaletteMode::History);
        assert_eq!(q.mode, PaletteMode::Commands);
        assert_eq!(q.text, "tab");

        let q = Query::parse("@git", PaletteMode::Commands);
        assert_eq!(q.mode, PaletteMode::History);
        assert_eq!(q.text, "git");

        let q = Query::parse("  @!  cargo", PaletteMode::Workflows);
        assert_eq!(q.mode, PaletteMode::FailedHistory);
        assert_eq!(q.text, "cargo");
        let q = Query::parse("  @!=  git status ", PaletteMode::Ai);
        assert_eq!(q.mode, PaletteMode::LiteralFailedHistory);
        assert_eq!(q.text, "git status ");
        let q = Query::parse("@! =git", PaletteMode::History);
        assert_eq!(q.mode, PaletteMode::FailedHistory);
        assert_eq!(q.text, "=git");
        assert_eq!(
            Query::parse("@ !git", PaletteMode::All).mode,
            PaletteMode::History
        );
        let q = Query::parse("@=!git", PaletteMode::All);
        assert_eq!(q.mode, PaletteMode::LiteralHistory);
        assert_eq!(q.text, "!git");

        let q = Query::parse("foo", PaletteMode::All);
        assert_eq!(q.mode, PaletteMode::All);
        assert_eq!(q.text, "foo");
    }

    #[test]
    fn exit_code_history_requires_a_complete_number_and_keeps_plain_text_literal() {
        for raw in [
            "@exit:101 =cargo test ",
            "@退出码：101　=cargo test ",
            "@EXIT：101 = cargo test ",
        ] {
            let query = Query::parse(raw, PaletteMode::Workflows);
            assert_eq!(
                query.mode,
                PaletteMode::FilteredHistory {
                    codes: Some(ExitCodes::parse("101").unwrap()),
                    literal: true
                }
            );
            assert_eq!(query.text, "cargo test ");
        }
        for raw in ["exit:001 cargo", "退出码:1 cargo"] {
            let query = Query::parse(raw, PaletteMode::History);
            assert_eq!(
                query.mode,
                PaletteMode::FilteredHistory {
                    codes: Some(ExitCodes::parse("1").unwrap()),
                    literal: false
                }
            );
            assert_eq!(query.text, "cargo");
            assert_eq!(Query::parse(raw, PaletteMode::All).mode, PaletteMode::All);
        }
        let escaped = Query::parse("@=exit:101", PaletteMode::History);
        assert_eq!(escaped.mode, PaletteMode::LiteralHistory);
        assert_eq!(escaped.text, "exit:101");
        assert_eq!(
            Query::parse("@exit", PaletteMode::All).mode,
            PaletteMode::History
        );
        let kb = KeybindingMap::from_defaults();
        for malformed in [
            "", " 0", "256", "-1", "+1", "0000", "１", "1..3", "1cargo", "1=cargo", "0,1-", "2-1",
            "1, 2", "1、999",
        ] {
            let raw = format!("@exit:{malformed}");
            let query = Query::parse(&raw, PaletteMode::Commands);
            assert_eq!(query.mode, PaletteMode::InvalidExitHistory, "{raw}");
            let matching = HistoryItem::new(raw.trim()).unwrap();
            assert!(gather(&query, &kb, &[matching], &[], 10).is_empty());
        }
    }

    #[test]
    fn directory_history_requires_one_complete_value_and_preserves_literal_text() {
        for raw in [
            "@cwd:\"my project\" =cargo test ",
            "@CWD：'my project'　= cargo test ",
            "@目录：“my project” =cargo test ",
            "@目录:‘my project’ =cargo test ",
            "@cwd:「my project」 =cargo test ",
            "@cwd:『my project』 =cargo test ",
        ] {
            let query = Query::parse(raw, PaletteMode::Workflows);
            assert_eq!(
                query.mode,
                PaletteMode::FilteredHistory {
                    codes: None,
                    literal: true
                }
            );
            assert_eq!(query.cwd.as_deref(), Some("my project"));
            assert_eq!(query.text, "cargo test ");
        }
        let plain = Query::parse("目录：项目 cargo", PaletteMode::History);
        assert_eq!(
            plain.mode,
            PaletteMode::FilteredHistory {
                codes: None,
                literal: false
            }
        );
        assert_eq!(plain.cwd.as_deref(), Some("项目"));
        assert_eq!(plain.text, "cargo");
        assert_eq!(
            Query::parse("cwd:project", PaletteMode::All).mode,
            PaletteMode::All
        );
        let escaped = Query::parse("@=cwd:project", PaletteMode::All);
        assert_eq!(escaped.mode, PaletteMode::LiteralHistory);
        assert_eq!(escaped.text, "cwd:project");
        let kb = KeybindingMap::from_defaults();
        for raw in [
            "@cwd:",
            "@cwd: project",
            "@cwd:''",
            "@cwd:\"  \" cargo",
            "@cwd:\"my project",
            "@目录：‘项目”",
            "@cwd:project”",
            "@cwd:\"my project\"cargo",
            "@目录：「项目」=cargo",
            "@cwd:『项目",
        ] {
            let query = Query::parse(raw, PaletteMode::All);
            assert_eq!(query.mode, PaletteMode::InvalidCwdHistory, "{raw}");
            assert!(gather(&query, &kb, &[HistoryItem::new(raw).unwrap()], &[], 10).is_empty());
        }
    }

    #[test]
    fn saved_filters_compose_only_before_the_command() {
        for raw in [
            "@cwd:\"my project\" exit:1,101 =cargo test ",
            "@EXIT:1、101 目录：“my project”　= cargo test ",
            "退出码：001，101 cwd:'my project' =cargo test ",
        ] {
            let query = Query::parse(raw, PaletteMode::History);
            assert_eq!(
                query.mode,
                PaletteMode::FilteredHistory {
                    codes: Some(ExitCodes::parse("1,101").unwrap()),
                    literal: true,
                }
            );
            assert_eq!(query.cwd.as_deref(), Some("my project"));
            assert_eq!(query.text, "cargo test ");
        }
        for (raw, text) in [
            ("@=exit:1 cwd:project", "exit:1 cwd:project"),
            ("@!=cwd:project exit:1", "cwd:project exit:1"),
            ("@exit:1 =cwd:project", "cwd:project"),
            ("@cwd:project =exit:1", "exit:1"),
            ("@exit:1 cwd:project =exit:1", "exit:1"),
            ("@exit:1 echo cwd:project", "echo cwd:project"),
            ("@cwd:project git exit:1", "git exit:1"),
            ("@exit:1 cwdx:project", "cwdx:project"),
            ("@cwd:\"exit:1 cwd:project\" =x", "x"),
        ] {
            assert_eq!(Query::parse(raw, PaletteMode::All).text, text, "{raw}");
        }
    }

    #[test]
    fn bad_second_filters_and_duplicate_aliases_never_fall_back_to_one_filter() {
        let kb = KeybindingMap::from_defaults();
        let item = HistoryItem::from_record((
            0,
            command_history::CommandHistoryRecord {
                command: "cargo test".into(),
                cwd: Some("/work".into()),
                exit_code: 1,
                end_time_ms: None,
            },
        ))
        .unwrap();
        for (raw, mode) in [
            ("@cwd:work exit:", PaletteMode::InvalidExitHistory),
            ("@cwd:work exit:1cargo", PaletteMode::InvalidExitHistory),
            ("@cwd:work 退出码：1,256", PaletteMode::InvalidExitHistory),
            ("@exit:1 目录：", PaletteMode::InvalidCwdHistory),
            ("@exit:1 cwd:\"work", PaletteMode::InvalidCwdHistory),
            ("@cwd:work 目录：work", PaletteMode::DuplicateHistoryFilter),
            ("@exit:1 EXIT:1", PaletteMode::DuplicateHistoryFilter),
            (
                "@exit:1 cwd:work 退出码：1",
                PaletteMode::DuplicateHistoryFilter,
            ),
            (
                "@目录：work exit:1 CWD:work",
                PaletteMode::DuplicateHistoryFilter,
            ),
        ] {
            let query = Query::parse(raw, PaletteMode::All);
            assert_eq!(query.mode, mode, "{raw}");
            assert!(query.mode.history_only());
            assert!(
                gather(&query, &kb, std::slice::from_ref(&item), &[], 1).is_empty(),
                "{raw}"
            );
        }
    }

    #[test]
    fn directory_history_uses_full_latest_saved_paths_and_matches_commands_separately() {
        let path = std::env::temp_dir().join(format!("palette-cwd-{}.jsonl", uuid::Uuid::new_v4()));
        let distant = format!("/{}项目/my project", "深".repeat(2048));
        let records = [
            ("cargo test", Some("/old"), 1),
            ("cargo moved", Some("/my project"), 101),
            ("cargo test", Some(distant.as_str()), 101),
            ("cargo check", Some("/项目/my project"), 0),
            ("cargo moved", None, 101),
            ("echo hello", Some("/my project/cargo"), 1),
        ];
        let data = records
            .into_iter()
            .map(|(command, cwd, exit_code)| {
                format!(
                    "{}\n",
                    serde_json::json!({"command": command, "cwd": cwd, "exit_code": exit_code})
                )
            })
            .collect::<String>();
        // The reader rejects group-writable files, including those created
        // with a developer's 0002 umask. Match a private history writer.
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        std::io::Write::write_all(&mut options.open(&path).unwrap(), data.as_bytes()).unwrap();
        let snapshot = history_snapshot(Some(&path), &["cargo live".into(), "cargo test".into()]);
        std::fs::remove_file(path).unwrap();
        let kb = KeybindingMap::from_defaults();
        let rows = |raw, limit| {
            gather(
                &Query::parse(raw, PaletteMode::All),
                &kb,
                &snapshot,
                &[],
                limit,
            )
        };
        let labels = |raw, limit| {
            rows(raw, limit)
                .into_iter()
                .map(|row| row.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("@cwd:project", 2), ["echo hello", "cargo check"]);
        assert_eq!(labels("@cwd:project =cargo", 1), ["cargo check"]);
        assert_eq!(labels("@cwd:\"my project\" cgt", 10), ["cargo test"]);
        assert_eq!(labels("@目录：项目 =cargo test", 10), ["cargo test"]);
        assert_eq!(labels("@exit:101 目录：项目 cgt", 10), ["cargo test"]);
        assert_eq!(labels("@cwd:project exit:0-1", 1), ["echo hello"]);
        assert_eq!(labels("@cwd:project exit:0-1 =cargo", 1), ["cargo check"]);
        assert!(rows("@exit:0 cwd:项目", 1)[0]
            .sublabel
            .as_deref()
            .unwrap()
            .contains("exit 0"));
        let result = rows("@cwd:\"my project\" exit:1,101 =cargo test", 1);
        assert_eq!(
            HistoryItem::command_for_copy(&snapshot, &result[0].accept),
            Some("cargo test")
        );
        assert!(result[0]
            .sublabel
            .as_deref()
            .unwrap()
            .ends_with("…  · exit 101"));
        for raw in [
            "@cwd:old",
            "@cwd:Project",
            "@cwd:project =",
            "@cwd:project =Cargo",
            "@cwd:project =my project",
            "@cwd:project =cargo moved",
            "@cwd:project =cargo live",
            "@cwd:project 101",
            "@cwd:project =cgt",
            "@cwd:exit",
            "@cwd:cargo cargo",
            "@exit:101 cwd:old",
            "@cwd:project exit:1 =cargo test",
            "@exit:101 cwd:project =cargo moved",
            "@exit:101 cwd:project =cargo live",
            "@cwd:project exit:101 =",
            "@cwd:project exit:101 101",
            "@exit:1 cwd:cargo cargo",
            "@exit:101 cwd:Project",
        ] {
            assert!(rows(raw, 10).is_empty(), "{raw}");
        }
        assert!(rows("@cwd:project", 0).is_empty());
        assert_eq!(labels("@", 2), ["cargo live", "cargo test"]);
    }

    #[test]
    fn empty_query_keeps_all_entries() {
        let kbmap = KeybindingMap::from_defaults();
        let entries = gather(
            &Query::new(PaletteMode::Commands, ""),
            &kbmap,
            &[],
            &[],
            100,
        );
        assert!(!entries.is_empty());
        assert!(entries.iter().all(|e| e.tier == 0));
    }

    #[test]
    fn collapse_actions_reach_palette_dispatch() {
        // Folding is only reachable per card, by its chevron. These are how
        // a keyboard user triages a long session at all.
        let bindings = KeybindingMap::from_defaults();
        for action in [
            Action::CollapseAllBlocks,
            Action::ExpandAllBlocks,
            Action::CollapseSelectedBlocks,
            Action::ExpandSelectedBlocks,
            Action::ToggleBlockCollapsed,
        ] {
            let entries = gather(
                &Query::new(PaletteMode::Commands, action.name()),
                &bindings,
                &[],
                &[],
                100,
            );
            assert!(
                entries.iter().any(
                    |entry| matches!(&entry.accept, Accept::Action(found) if *found == action)
                ),
                "palette must offer {}",
                action.name()
            );
        }
    }

    #[test]
    fn delete_selected_blocks_reaches_the_palette() {
        let bindings = KeybindingMap::from_defaults();
        let entries = gather(
            &Query::new(PaletteMode::Commands, "delete selected"),
            &bindings,
            &[],
            &[],
            100,
        );
        assert!(entries.iter().any(|entry| {
            matches!(&entry.accept, Accept::Action(Action::DeleteSelectedBlocks))
        }));
    }

    #[test]
    fn workflows_appear_under_colon_prefix() {
        let kbmap = KeybindingMap::from_defaults();
        let wf = Workflow {
            name: "Git rebase".to_string(),
            description: "rebase onto target".to_string(),
            command: "git rebase {{t}}".to_string(),
            tags: vec!["git".to_string()],
            shell: None,
            args: vec![],
            source_path: Some(std::path::PathBuf::from("/tmp/wf.yaml")),
        };
        let q = Query::parse(":rebase", PaletteMode::All);
        assert_eq!(q.mode, PaletteMode::Workflows);
        let entries = gather(&q, &kbmap, &[], std::slice::from_ref(&wf), 50);
        assert_eq!(entries.len(), 1, "got {entries:?}");
        assert!(matches!(entries[0].accept, Accept::RunWorkflow(_)));
    }

    /// A workflow's tags are the field an author writes specifically to make
    /// it findable, and they were the one field the palette never searched.
    #[test]
    fn a_workflow_is_findable_by_its_tags() {
        let kbmap = KeybindingMap::from_defaults();
        let workflows = [
            Workflow {
                name: "Tunnel".to_string(),
                description: "ssh forward".to_string(),
                command: "ssh -L {{p}}".to_string(),
                tags: vec!["deploy".to_string(), "net".to_string()],
                shell: None,
                args: vec![],
                source_path: Some(std::path::PathBuf::from("/tmp/tunnel.yaml")),
            },
            Workflow {
                name: "Unrelated".to_string(),
                description: "nothing".to_string(),
                command: "true".to_string(),
                tags: vec![],
                shell: None,
                args: vec![],
                source_path: Some(std::path::PathBuf::from("/tmp/other.yaml")),
            },
        ];
        let query = Query::parse(":deploy", PaletteMode::All);
        let entries = gather(&query, &kbmap, &[], &workflows, 50);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.label.as_str())
                .collect::<Vec<_>>(),
            vec!["⚙ Tunnel"],
            "the tag is what makes this workflow reachable at all"
        );

        // A name match still outranks a tag match, so tags widen the result
        // set without reordering it.
        let named = Workflow {
            name: "Deploy".to_string(),
            description: String::new(),
            command: "make deploy".to_string(),
            tags: vec![],
            shell: None,
            args: vec![],
            source_path: Some(std::path::PathBuf::from("/tmp/deploy.yaml")),
        };
        let both = [workflows[0].clone(), named];
        let entries = gather(&query, &kbmap, &[], &both, 50);
        assert_eq!(entries[0].label, "⚙ Deploy");
        assert_eq!(entries[1].label, "⚙ Tunnel");
    }

    /// A tag may contain interior spaces — core's `validate_display_field`
    /// rejects only empty, oversized, control and bidi text — so the hint must
    /// be built from the tag list itself and never by re-splitting the
    /// space-joined text the matcher searches. `big deploy` rendered as
    /// `big,deploy` shows the author two tags they never wrote.
    #[test]
    fn a_tag_containing_a_space_is_one_tag_in_the_hint() {
        let kbmap = KeybindingMap::from_defaults();
        let workflows = [Workflow {
            name: "Tunnel".to_string(),
            description: "ssh forward".to_string(),
            command: "ssh -L {{p}}".to_string(),
            tags: vec!["big deploy".to_string(), "net".to_string()],
            shell: None,
            args: vec![],
            source_path: Some(std::path::PathBuf::from("/tmp/tunnel.yaml")),
        }];

        let query = Query::parse(":", PaletteMode::All);
        let entries = gather(&query, &kbmap, &[], &workflows, 50);
        assert_eq!(
            entries[0].right.as_deref(),
            Some(":big deploy,net"),
            "the comma separates tags; a space inside one does not"
        );

        // And the space-joined search text is still what makes it findable, so
        // the honest hint costs nothing on the matching side.
        let query = Query::parse(":deploy", PaletteMode::All);
        let entries = gather(&query, &kbmap, &[], &workflows, 50);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.label.as_str())
                .collect::<Vec<_>>(),
            vec!["⚙ Tunnel"]
        );
    }

    /// Actions carry their keybinding in `right`, which must stay out of the
    /// search: "ctrl" would otherwise return every bound action there is.
    #[test]
    fn a_keybinding_hint_is_not_searchable_text() {
        let kbmap = KeybindingMap::from_defaults();
        let query = Query::new(PaletteMode::Commands, "Ctrl");
        let entries = gather(&query, &kbmap, &[], &[], 500);
        let matcher = SkimMatcherV2::default().smart_case();
        for entry in &entries {
            assert!(
                matcher.fuzzy_match(&entry.label, &query.text).is_some(),
                "{:?} matched only through its keybinding hint {:?}",
                entry.label,
                entry.right
            );
            let mut original = entry.clone();
            original.score = 0;
            let mut changed_hint = original.clone();
            changed_hint.right = Some("Unrelated shortcut hint".into());
            let mut before = Vec::new();
            let mut after = Vec::new();
            push_if_match(&matcher, &query.text, original, &mut before);
            push_if_match(&matcher, &query.text, changed_hint, &mut after);
            assert_eq!(before.len(), 1);
            assert_eq!(after.len(), 1);
            assert_eq!(before[0].label, after[0].label);
            assert_eq!(before[0].score, after[0].score);
        }
        // A hint-only match must be rejected independently of the action list.
        let mut matches = Vec::new();
        push_if_match(
            &matcher,
            &query.text,
            Entry {
                tier: 0,
                score: 0,
                label: "Open".into(),
                sublabel: None,
                right: Some("Ctrl+O".into()),
                search_extra: None,
                accept: Accept::TypeCommand("".into()),
            },
            &mut matches,
        );
        assert!(matches.is_empty());
    }

    #[test]
    fn query_filtering_uses_snapshot_until_the_next_load() {
        let path = std::env::temp_dir().join(format!(
            "anvil-palette-history-snapshot-{}.jsonl",
            std::process::id()
        ));
        std::fs::write(&path, "{\"command\":\"before\",\"exit_code\":0}\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let snapshot = history_snapshot(Some(&path), &[]);

        // Simulate another process replacing/appending history while the
        // palette remains open. Filtering the existing snapshot must not touch
        // disk, while the next opening must observe the new contents.
        std::fs::write(&path, "{\"command\":\"after\",\"exit_code\":0}\n").unwrap();
        let kbmap = KeybindingMap::from_defaults();
        let query = Query::new(PaletteMode::History, "");
        let cached = gather(&query, &kbmap, &snapshot, &[], 10);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].label, "before");

        let refreshed = history_snapshot(Some(&path), &[]);
        let reopened = gather(&query, &kbmap, &refreshed, &[], 10);
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened[0].label, "after");

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn opening_snapshot_merges_live_then_persisted_with_safe_dedup_and_bound() {
        let path = std::env::temp_dir().join(format!(
            "anvil-palette-merged-history-{}.jsonl",
            std::process::id()
        ));
        std::fs::write(
            &path,
            concat!(
                "{\"command\":\"persisted oldest\",\"exit_code\":0}\n",
                "{\"command\":\"duplicate\",\"exit_code\":1}\n",
                "{\"command\":\"persisted newest\",\"exit_code\":0}\n",
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        let live = vec![
            "live newest".to_string(),
            "duplicate".to_string(),
            "bad\ncommand".to_string(),
        ];
        let snapshot = history_snapshot(Some(&path), &live);
        let commands: Vec<_> = snapshot
            .iter()
            .map(|record| record.command.as_ref())
            .collect();
        assert_eq!(
            commands,
            [
                "live newest",
                "duplicate",
                "persisted newest",
                "persisted oldest",
            ]
        );

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_history_uses_only_the_latest_saved_outcome_for_each_command() {
        let path = std::env::temp_dir().join(format!("palette-{}.jsonl", uuid::Uuid::new_v4()));
        std::fs::write(
            &path,
            concat!(
                "{\"command\":\"fixed\",\"exit_code\":2}\n",
                "{\"command\":\"fixed\",\"exit_code\":0}\n",
                "{\"command\":\"interrupted\",\"exit_code\":1}\n",
                "{\"command\":\"interrupted\",\"exit_code\":130}\n",
                "{\"command\":\"stopped\",\"exit_code\":148}\n",
                "{\"command\":\"pipe\",\"exit_code\":141}\n",
                "{\"command\":\"term\",\"exit_code\":143}\n",
                "{\"command\":\"missing\"}\n",
                "{\"command\":\"unknown\",\"exit_code\":null}\n",
                "{\"command\":\"  \",\"exit_code\":1}\n",
                "{\"command\":\"echo\\u202ehidden\",\"exit_code\":1}\n",
                "{\"command\":\"cargo test\",\"exit_code\":0}\n",
                "{\"command\":\"cargo test\",\"exit_code\":2,\"cwd\":\"/old\"}\n",
                "{\"command\":\"cargo test\",\"exit_code\":101,\"cwd\":\"/rust\\u202eproject\"}\n",
                "{\"command\":\"run cargo fmt\",\"exit_code\":1}\n",
                "{\"command\":\"部署\",\"exit_code\":137}\n",
                "{\"command\":\"partial\",\"exit_code\":2}",
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let live = ["cargo test", "live only", "fixed", "cargo test"].map(str::to_string);
        let cancelled = AtomicBool::new(true);
        assert!(load_history_snapshot(Some(&path), &[], &cancelled).is_empty());
        assert!(load_history_snapshot(Some(&path), &live, &cancelled).is_empty());
        let snapshot = history_snapshot(Some(&path), &live);
        let mut full = (0..HISTORY_SNAPSHOT_LIMIT)
            .map(|i| format!("live-{i}"))
            .collect::<Vec<_>>();
        full[HISTORY_SNAPSHOT_LIMIT - 1] = "cargo test".into();
        let full = history_snapshot(Some(&path), &full);
        std::fs::remove_file(path).unwrap();
        let kb = KeybindingMap::from_defaults();
        let results = |raw: &str, history: &[HistoryItem], limit| {
            gather(
                &Query::parse(raw, PaletteMode::All),
                &kb,
                history,
                &[],
                limit,
            )
        };
        let failed = results("@!", &snapshot, 20);
        let labels = failed.iter().map(|e| e.label.as_str()).collect::<Vec<_>>();
        assert_eq!(labels, ["部署", "run cargo fmt", "cargo test"]);
        assert_eq!(results("@!", &snapshot, 1)[0].label, "部署");
        assert!(results("@!", &snapshot, 0).is_empty());
        assert_eq!(results("@!cgt", &snapshot, 1)[0].label, "cargo test");
        let matched = results("@!rust", &snapshot, 1);
        assert_eq!(
            matched[0].sublabel.as_deref(),
            Some("/rust�project  · exit 101")
        );
        let Accept::TypeCommand(command) = &matched[0].accept else {
            panic!("insert only")
        };
        assert!(Arc::ptr_eq(command, &snapshot[0].command));
        // The live duplicate is first in ordinary history but older in the
        // saved file. Limit only after restoring the saved failure order.
        let literal = results("@!=cargo", &snapshot, 20);
        assert_eq!(
            literal.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(),
            ["run cargo fmt", "cargo test"]
        );
        assert_eq!(literal[1].sublabel, matched[0].sublabel);
        assert_eq!(literal[1].accept, matched[0].accept);
        assert_eq!(results("@!=cargo", &snapshot, 1)[0].label, "run cargo fmt");
        assert_eq!(results("@!=cargo t", &snapshot, 1)[0].label, "cargo test");
        assert_eq!(results("@!=部署", &snapshot, 1)[0].label, "部署");
        assert!(results("@!=cargo", &snapshot, 0).is_empty());
        for raw in [
            "@!=",
            "@!=  ",
            "@!=cgt",
            "@!=Cargo",
            "@!=rust",
            "@!=exit 101",
            "@!=fixed",
            "@!=interrupted",
            "@!=stopped",
            "@!=missing",
            "@!=unknown",
            "@!=live",
            "@!=partial",
            "@!=hidden",
        ] {
            assert!(results(raw, &snapshot, 20).is_empty(), "{raw:?}");
        }
        // Ordinary and literal history retain live order and hide the saved
        // metadata. The live command alone cannot provide an outcome.
        for raw in ["@", "@=cargo"] {
            let entries = results(raw, &snapshot, 1);
            assert_eq!(entries[0].label, "cargo test");
            assert_eq!(entries[0].sublabel.as_deref(), Some(""));
        }
        assert!(results("@rust", &snapshot, 10).is_empty());
        assert!(results("@!", &history_snapshot(None, &live), 10).is_empty());
        assert_eq!(full.len(), HISTORY_SNAPSHOT_LIMIT);
        let matches = results("@!", &full, 10);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].label, "cargo test");
        assert_eq!(results("@!=cargo", &full, 1)[0].label, "cargo test");

        // Exact exit codes do not inherit the failure classification.
        let by_code = |raw: &str| results(raw, &snapshot, 10);
        for (query, expected) in [
            ("@exit:0", "fixed"),
            ("@exit:130", "interrupted"),
            ("@退出码：148", "stopped"),
            ("@exit:141", "pipe"),
            ("@exit:143", "term"),
            ("@exit:101 cgt", "cargo test"),
            ("@exit:101 rust", "cargo test"),
            ("@exit:101 =cargo t", "cargo test"),
            ("@exit:137 =部署", "部署"),
        ] {
            let rows = by_code(query);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(
                HistoryItem::command_for_copy(&snapshot, &rows[0].accept),
                Some(expected)
            );
        }
        let mixed = by_code("@退出码：0、101,130-137");
        assert_eq!(
            mixed
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            ["部署", "cargo test", "interrupted", "fixed"]
        );
        assert_eq!(mixed[3].sublabel.as_deref(), Some("exit 0"));
        assert!(mixed[1].sublabel.as_deref().unwrap().ends_with("exit 101"));
        assert_eq!(by_code("@exit:0-2,101 =cargo test").len(), 1);
        assert_eq!(by_code("@exit:000")[0].sublabel.as_deref(), Some("exit 0"));
        for raw in [
            "@exit:2",
            "@exit:1 =interrupted",
            "@exit:101 =",
            "@exit:101 =rust",
            "@exit:101 =Cargo",
            "@exit:0 live",
        ] {
            assert!(by_code(raw).is_empty(), "{raw}");
        }
        assert!(results("@exit:0", &history_snapshot(None, &live), 10).is_empty());
        assert_eq!(results("@exit:101", &full, 1)[0].label, "cargo test");
    }

    #[test]
    fn exact_exit_history_applies_the_limit_in_saved_order_even_for_live_duplicates() {
        let kb = KeybindingMap::from_defaults();
        let history = ["run first", "run second", "run last"]
            .into_iter()
            .enumerate()
            .map(|(index, command)| {
                let mut item = HistoryItem::new(command).unwrap();
                item.attach_saved(
                    2 - index,
                    command_history::CommandHistoryRecord {
                        command: command.into(),
                        cwd: Some("/tmp/project".into()),
                        exit_code: 255,
                        end_time_ms: None,
                    },
                );
                item
            })
            .collect::<Vec<_>>();
        for raw in [
            "@exit:255",
            "@exit:255 =run",
            "@exit:127-255,0",
            "@exit:0,255 =run",
            "@cwd:project exit:0,255 =run",
            "@exit:255 cwd:project",
        ] {
            let query = Query::parse(raw, PaletteMode::All);
            assert!(gather(&query, &kb, &history, &[], 0).is_empty());
            let results = gather(&query, &kb, &history, &[], 2);
            assert_eq!(
                results.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(),
                ["run last", "run second"]
            );
        }
    }

    #[test]
    fn long_history_folders_leave_room_for_the_matching_exit_code() {
        let record = command_history::CommandHistoryRecord {
            command: "cargo test".into(),
            cwd: Some("/项目".repeat(1024)),
            exit_code: 101,
            end_time_ms: None,
        };
        let label = history_sublabel(&record);
        assert!(label.len() <= MAX_PALETTE_METADATA_DISPLAY_BYTES);
        assert!(label.ends_with("…  · exit 101"));
    }

    #[test]
    fn history_palette_rejects_visual_spoof_commands_and_sanitizes_metadata() {
        let history = vec![
            command_history::CommandHistoryRecord {
                command: "echo safe\u{00ad}hidden".into(),
                cwd: Some("/tmp/hidden\u{e0020}cwd".into()),
                exit_code: 0,
                end_time_ms: None,
            },
            command_history::CommandHistoryRecord {
                command: "echo visible".into(),
                cwd: Some("/tmp/safe\u{202e}cwd".into()),
                exit_code: 1,
                end_time_ms: None,
            },
        ];
        let history = history
            .into_iter()
            .enumerate()
            .filter_map(HistoryItem::from_record)
            .collect::<Vec<_>>();
        let entries = gather(
            &Query::new(PaletteMode::History, ""),
            &KeybindingMap::from_defaults(),
            &history,
            &[],
            10,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, "echo visible");
        let sublabel = entries[0].sublabel.as_deref().unwrap();
        assert!(!sublabel.contains('\u{202e}'));
        assert!(sublabel.contains('\u{fffd}'));
    }

    #[cfg(unix)]
    #[test]
    fn history_palette_file_open_is_nonblocking_no_follow_and_regular_only() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let root = std::env::temp_dir().join(format!(
            "anvil-palette-safe-open-{}-{}",
            std::process::id(),
            relm4::gtk::glib::uuid_string_random()
        ));
        std::fs::create_dir(&root).unwrap();
        let fifo = root.join("history.fifo");
        let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { nix::libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        assert!(read_history_checked(&fifo, 10).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));

        let target = root.join("target.jsonl");
        std::fs::write(&target, "{\"command\":\"safe\",\"exit_code\":0}\n").unwrap();
        let link = root.join("history.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_history_checked(&link, 10).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_search_reaches_past_clipped_labels_without_changing_inserted_text() {
        for prefix in ["x".repeat(8192), "界".repeat(4096), "x".repeat(40_000)] {
            let command = format!("echo {prefix} --needle-after-preview");
            let history = history_snapshot(None, std::slice::from_ref(&command));
            let entries = gather(
                &Query::parse("@needle-after-preview", PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &history,
                &[],
                10,
            );
            assert_eq!(entries.len(), 1);
            assert!(!entries[0].label.contains("needle-after-preview"));
            assert!(
                matches!(&entries[0].accept, Accept::TypeCommand(value) if value.as_ref() == command)
            );
            // A pasted full command must also avoid a quadratic score pass.
            let exact = gather(
                &Query::new(PaletteMode::History, &command),
                &KeybindingMap::from_defaults(),
                &history,
                &[],
                10,
            );
            assert_eq!(exact.len(), 1);
            let missing = gather(
                &Query::parse("@definitely-absent", PaletteMode::All),
                &KeybindingMap::from_defaults(),
                &history,
                &[],
                10,
            );
            assert!(missing.is_empty());
        }
    }

    #[test]
    fn literal_history_matches_only_safe_command_text_in_snapshot_order() {
        let kb = KeybindingMap::from_defaults();
        let record = |command: &str| command_history::CommandHistoryRecord {
            command: command.into(),
            cwd: Some("/git status".into()),
            exit_code: 1,
            end_time_ms: None,
        };
        let history = [
            record("git status\nrm"),
            record("git status\u{ad}"),
            record(&format!(
                "git status{}",
                "x".repeat(crate::review_input::MAX_REVIEW_INPUT_BYTES)
            )),
            record("pwd"),
            record("Git status"),
            record("git  status"),
            record("git status --short"),
            record("git status"),
            record("echo '?部署[.*]'"),
        ];
        let history = history
            .into_iter()
            .enumerate()
            .filter_map(HistoryItem::from_record)
            .collect::<Vec<_>>();
        let result = |text, limit| {
            gather(
                &Query::parse(text, PaletteMode::All),
                &kb,
                &history,
                &[],
                limit,
            )
            .into_iter()
            .map(|e| e.accept)
            .collect::<Vec<_>>()
        };
        let both = [
            Accept::TypeCommand("git status --short".into()),
            Accept::TypeCommand("git status".into()),
        ];
        assert_eq!(result("  @= git status", 10), both);
        assert_eq!(result("@=git status", 1), both[..1]);
        assert_eq!(result("@=git status ", 10), both[..1]);
        assert!(result("@=git status", 0).is_empty());
        assert!(result("@=  ", 10).is_empty());
        assert!(result("@=exit 1", 10).is_empty());
        assert_eq!(result("@!=git status", 10), both);
        assert_eq!(result("@!=git status ", 10), both[..1]);
        assert_eq!(result("@!=?部署[.*]", 10), result("@=?部署[.*]", 10));
        assert_eq!(
            result("@=?部署[.*]", 10),
            [Accept::TypeCommand("echo '?部署[.*]'".into())]
        );
        assert_eq!(
            Query::parse("@ =foo", PaletteMode::All).mode,
            PaletteMode::History
        );
    }

    #[test]
    fn literal_history_shows_distant_hits_and_shares_the_whole_command() {
        let command = format!("echo {}--指定=42", "界".repeat(4096));
        let history = history_snapshot(None, std::slice::from_ref(&command));
        let hits = gather(
            &Query::parse("@=--指定=42", PaletteMode::Ai),
            &KeybindingMap::from_defaults(),
            &history,
            &[],
            1,
        );
        assert_eq!(hits.len(), 1);
        assert!(hits[0].label.starts_with("echo 界"));
        assert!(hits[0].label.contains(" … "));
        assert!(hits[0].label.ends_with("--指定=42"));
        let Accept::TypeCommand(value) = &hits[0].accept else {
            panic!("expected a history insertion");
        };
        assert_eq!(value.as_ref(), command);
        assert!(Arc::ptr_eq(value, &history[0].command));
        assert_eq!(
            HistoryItem::command_for_copy(&history, &hits[0].accept),
            Some(command.as_str())
        );
        let reopened = history_snapshot(None, &[command]);
        assert!(HistoryItem::command_for_copy(&reopened, &hits[0].accept).is_none());
        for other in [
            Accept::TypeCommand("".into()),
            Accept::Action(Action::Copy),
            Accept::AskAi("suggest commands".into()),
            Accept::RunWorkflow("deploy".into()),
        ] {
            assert!(HistoryItem::command_for_copy(&history, &other).is_none());
        }
    }

    #[test]
    fn literal_history_keeps_distinct_options_visible_when_commands_fit() {
        let commands = ["prod", "test"].map(|target| {
            format!(
                "deploy {} --target={target} {} --check",
                "a".repeat(40),
                "b".repeat(60)
            )
        });
        let history = history_snapshot(None, &commands);
        let hits = gather(
            &Query::parse("@=--check", PaletteMode::History),
            &KeybindingMap::from_defaults(),
            &history,
            &[],
            2,
        );
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].label, commands[0]);
        assert_eq!(hits[1].label, commands[1]);
    }

    #[test]
    fn history_label_bounds_both_sides_of_a_unicode_literal_match() {
        let cmd = format!("echo {}标记{}", "😀".repeat(128), "文".repeat(4096));
        let item = HistoryItem::new(&cmd).unwrap();
        let label = history_entry(
            &item,
            1,
            cmd.find("标记").unwrap(),
            PaletteMode::LiteralHistory,
        )
        .label;
        assert!(label.contains("标记"));
        assert_eq!(label.matches('…').count(), 2);
        assert!(label.len() <= MAX_PALETTE_METADATA_DISPLAY_BYTES);
        assert_eq!(
            history_entry(&item, 1, 0, PaletteMode::History).label,
            crate::review_input::safe_inline_display(&cmd, MAX_PALETTE_METADATA_DISPLAY_BYTES)
        );
    }

    #[test]
    fn limited_history_preserves_ranking_safety_and_metadata_matches() {
        let kb = KeybindingMap::from_defaults();
        let record = |command: &str, cwd: &str| command_history::CommandHistoryRecord {
            command: command.into(),
            cwd: Some(cwd.into()),
            exit_code: 0,
            end_time_ms: None,
        };
        let history = [
            record("bad\ncommand", "cargo"),
            record("pwd", "/projects/cargo"),
            record("run cargo fmt", ""),
            record("run cargo doc", ""),
            record("cargo", ""),
        ];
        let history = history
            .into_iter()
            .enumerate()
            .filter_map(HistoryItem::from_record)
            .collect::<Vec<_>>();
        for text in ["@", "@cargo", "cargo", ""] {
            let query = Query::parse(text, PaletteMode::All);
            let result = |limit| {
                gather(&query, &kb, &history, &[], limit)
                    .into_iter()
                    .map(|e| e.accept)
                    .collect::<Vec<_>>()
            };
            let full = result(usize::MAX);
            if text == "@" {
                assert_eq!(full[0], Accept::TypeCommand("pwd".into()));
                assert_eq!(full.len(), 4);
            } else if text == "@cargo" {
                assert_eq!(full.len(), 4);
                assert_eq!(full.last(), Some(&Accept::TypeCommand("pwd".into())));
                assert_eq!(full[0], Accept::TypeCommand("cargo".into()));
                assert_eq!(full[1], Accept::TypeCommand("run cargo fmt".into()));
                assert_eq!(full[2], Accept::TypeCommand("run cargo doc".into()));
            }
            for limit in [0, 1, 2, full.len() - 1] {
                assert_eq!(result(limit), full[..limit], "{text:?} limit {limit}");
            }
        }
    }

    #[test]
    fn limited_fuzzy_and_status_results_preserve_the_full_snapshot_order() {
        let kb = KeybindingMap::from_defaults();
        let history: Vec<_> = (0..HISTORY_SNAPSHOT_LIMIT)
            .map(|i| {
                let rank = (i * 997) % HISTORY_SNAPSHOT_LIMIT;
                let command = if i % 3 == 0 {
                    format!("cargo run {i}")
                } else {
                    format!("run cargo test {i}")
                };
                HistoryItem::from_record((
                    rank,
                    command_history::CommandHistoryRecord {
                        command,
                        cwd: None,
                        exit_code: (i % 4) as i32,
                        end_time_ms: None,
                    },
                ))
                .unwrap()
            })
            .collect();
        for raw in ["@cargo", "@exit:0-1,3", "@exit:1-2 cargo", "@!cargo"] {
            let query = Query::parse(raw, PaletteMode::All);
            let labels = |limit| {
                gather(&query, &kb, &history, &[], limit)
                    .into_iter()
                    .map(|row| row.label)
                    .collect::<Vec<_>>()
            };
            let full = labels(usize::MAX);
            for limit in [1, 2, 50, full.len() - 1] {
                assert_eq!(labels(limit), full[..limit], "{raw} limit {limit}");
            }
        }
    }

    #[test]
    fn bounded_matcher_preserves_short_query_scores() {
        let original = SkimMatcherV2::default().smart_case();
        for needle in ["nt", "cargo", "ct", "部署", "missing", ""] {
            let max_columns = (64 * 1024 / needle.len().max(1)).max(1);
            let bounded = SkimMatcherV2::default()
                .smart_case()
                .element_limit(max_columns * 2);
            for text in ["New tab", "cargo test --release", "cargo build", "部署检查"] {
                assert_eq!(
                    bounded.fuzzy_match(text, needle),
                    original.fuzzy_match(text, needle)
                );
            }
        }
    }
}
