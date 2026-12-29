//! css — extracted from block_view (mechanical split, no logic changes)
use crate::config::Config;
use gtk::gdk::RGBA;
use relm4::gtk;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_GIT_POINTER_BYTES: u64 = 16 * 1024;
const MAX_BRANCH_DISPLAY_CHARS: usize = 256;
/// A negative lookup is useful while restoring many cards, but must not hide a
/// repository created immediately afterwards for long.
const GIT_NEGATIVE_CACHE_TTL: Duration = Duration::from_millis(200);
/// Distinct working directories remembered at once.
const GIT_BRANCH_CACHE_ENTRIES: usize = 64;

#[cfg(test)]
thread_local! {
    static GIT_BRANCH_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// Cards are built on the GTK thread only, so this needs no lock. Positive
    /// entries remember only the HEAD locator: HEAD itself is read for every
    /// card so a branch switch is visible immediately. Negative entries get a
    /// short TTL because walking a non-repository path is the expensive miss.
    static GIT_BRANCH_CACHE: RefCell<GitBranchCache> =
        const { RefCell::new(GitBranchCache::new()) };
}

#[derive(Clone, Debug)]
enum GitHeadCacheValue {
    Found(PathBuf),
    Missing { resolved_at: Instant },
}

#[derive(Debug)]
struct GitBranchCache {
    entries: VecDeque<(String, GitHeadCacheValue)>,
}

#[derive(Debug)]
enum GitHeadCacheHit {
    Found(PathBuf),
    Missing,
    None,
}

impl GitBranchCache {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    fn get(&mut self, cwd: &str, now: Instant) -> GitHeadCacheHit {
        let Some(index) = self.entries.iter().position(|(key, _)| key == cwd) else {
            return GitHeadCacheHit::None;
        };
        let (_, value) = self.entries.remove(index).expect("cache index exists");
        match value {
            GitHeadCacheValue::Found(head) => {
                self.entries
                    .push_back((cwd.to_string(), GitHeadCacheValue::Found(head.clone())));
                GitHeadCacheHit::Found(head)
            }
            GitHeadCacheValue::Missing { resolved_at }
                if now.saturating_duration_since(resolved_at) < GIT_NEGATIVE_CACHE_TTL =>
            {
                self.entries
                    .push_back((cwd.to_string(), GitHeadCacheValue::Missing { resolved_at }));
                GitHeadCacheHit::Missing
            }
            GitHeadCacheValue::Missing { .. } => GitHeadCacheHit::None,
        }
    }

    fn remove(&mut self, cwd: &str) {
        if let Some(index) = self.entries.iter().position(|(key, _)| key == cwd) {
            self.entries.remove(index);
        }
    }

    fn insert(&mut self, cwd: &str, value: GitHeadCacheValue) {
        self.remove(cwd);
        self.entries.push_back((cwd.to_string(), value));
        while self.entries.len() > GIT_BRANCH_CACHE_ENTRIES {
            self.entries.pop_front();
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Vertical chrome the `.block-active` holder adds around the live VTE:
/// 2px top margin + 2px bottom margin + 3px top padding + 3px bottom padding
/// = 10px. The top/bottom borders became `outline`, which does not take part in
/// layout, and the 1px each used to contribute moved into the padding.
///
/// Used by the live-surface layout to subtract chrome from the visible page
/// before computing how many VTE rows fit. Keep both values in sync with the
/// normal and `.block-active.block-compact` rules below.
pub(crate) const BLOCK_ACTIVE_VCHROME_PX: i32 = 10;
/// Compact mode: 1px top/bottom margin + 1px top/bottom padding (the border
/// that used to supply those pixels is now a layout-free `outline`).
pub(crate) const BLOCK_ACTIVE_COMPACT_VCHROME_PX: i32 = 4;

pub(crate) fn rgba_to_hex(c: &RGBA) -> String {
    format!(
        "#{:02x}{:02x}{:02x}",
        (c.red() * 255.0) as u8,
        (c.green() * 255.0) as u8,
        (c.blue() * 255.0) as u8,
    )
}

fn shorten_path_with_home(path: &str, home: Option<&Path>) -> String {
    let path_obj = Path::new(path);
    let display = match home
        .filter(|home| !home.as_os_str().is_empty())
        .and_then(|home| path_obj.strip_prefix(home).ok())
    {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.to_string_lossy()),
        None => path.to_string(),
    };
    let parts: Vec<&str> = display.split('/').filter(|part| !part.is_empty()).collect();
    if parts.len() <= 3 {
        display
    } else {
        format!("…/{}", parts[parts.len() - 2..].join("/"))
    }
}

pub(crate) fn shorten_path(path: &str) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    shorten_path_with_home(path, home.as_deref())
}

/// Branch for the card's context chip, with its HEAD locator memoized.
///
/// The chip is built once per card and a restored session builds every card in
/// one pass. Remembering the locator avoids repeating the directory walk, while
/// reading HEAD on each call makes branch switches visible without a stale TTL.
pub(crate) fn git_branch_for(cwd: &str) -> Option<String> {
    git_branch_for_at(cwd, Instant::now())
}

fn git_branch_for_at(cwd: &str, now: Instant) -> Option<String> {
    match GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().get(cwd, now)) {
        GitHeadCacheHit::Found(head_path) => match read_git_head(&head_path) {
            Some(branch) => return branch,
            None => {
                // A worktree can replace its `.git` pointer. If the remembered
                // HEAD disappeared (or became unsafe), discard the locator and
                // perform exactly one fresh resolution below.
                GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().remove(cwd));
            }
        },
        GitHeadCacheHit::Missing => return None,
        GitHeadCacheHit::None => {}
    }

    let head_path = git_head_locator_uncached(cwd);
    match head_path {
        Some(head_path) => {
            GIT_BRANCH_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .insert(cwd, GitHeadCacheValue::Found(head_path.clone()));
            });
            read_git_head(&head_path).flatten()
        }
        None => {
            GIT_BRANCH_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .insert(cwd, GitHeadCacheValue::Missing { resolved_at: now });
            });
            None
        }
    }
}

/// Cheap git-branch lookup for the context chip: walk up from `cwd` to find a
/// `.git` dir (or `.git` file for worktrees/submodules), then read `HEAD`. No
/// subprocess, no dirty-state — just the branch name (or short SHA if detached).
pub(crate) fn git_branch_uncached(cwd: &str) -> Option<String> {
    let head_path = git_head_locator_uncached(cwd)?;
    read_git_head(&head_path).flatten()
}

fn git_head_locator_uncached(cwd: &str) -> Option<PathBuf> {
    #[cfg(test)]
    GIT_BRANCH_WALKS.with(|walks| walks.set(walks.get().saturating_add(1)));

    let mut dir: Option<&Path> = Some(Path::new(cwd));
    while let Some(d) = dir {
        let dot_git = d.join(".git");
        let file_type = std::fs::symlink_metadata(&dot_git)
            .ok()
            .map(|metadata| metadata.file_type());
        let head_path: Option<PathBuf> = match file_type {
            Some(file_type) if file_type.is_dir() => Some(dot_git.join("HEAD")),
            Some(file_type) if file_type.is_file() => {
                // "gitdir: <path>" → real git dir lives elsewhere
                read_small_git_file(&dot_git).and_then(|c| {
                    c.strip_prefix("gitdir:").map(|p| {
                        let g = Path::new(p.trim());
                        if g.is_absolute() {
                            g.join("HEAD")
                        } else {
                            d.join(g).join("HEAD")
                        }
                    })
                })
            }
            _ => None,
        };
        if let Some(head_path) = head_path {
            return Some(head_path);
        }
        dir = d.parent();
    }
    None
}

/// `None` is an I/O or safety failure; `Some(None)` is readable HEAD content
/// which is neither a branch ref nor a detached commit.
fn read_git_head(path: &Path) -> Option<Option<String>> {
    let head = read_small_git_file(path)?;
    let head = head.trim();
    if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
        return Some(sanitize_branch(branch));
    }
    // Detached HEAD: show short SHA.
    if head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(Some(head[..7].to_string()));
    }
    Some(None)
}

fn read_small_git_file(path: &Path) -> Option<String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_GIT_POINTER_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_GIT_POINTER_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_GIT_POINTER_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn sanitize_branch(branch: &str) -> Option<String> {
    let branch = branch.trim();
    if branch.is_empty() {
        return None;
    }
    let mut output = String::new();
    let mut chars = branch.chars();
    for ch in chars.by_ref().take(MAX_BRANCH_DISPLAY_CHARS) {
        if ch.is_control() || crate::review_input::is_visual_spoofing_character(ch) {
            output.push('\u{fffd}');
        } else {
            output.push(ch);
        }
    }
    if chars.next().is_some() {
        output.push('…');
    }
    Some(output)
}

pub(crate) fn chrono_local_offset_secs() -> i64 {
    use nix::libc;
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm.tm_gmtoff
    }
}

// ─── CSS ──────────────────────────────────────────────────────────────────────

fn block_css(config: &Config) -> String {
    let fg = &config.foreground;
    let bg = &config.background;
    let bg_hex = rgba_to_hex(bg);
    let fg_hex = rgba_to_hex(fg);
    let dim_fg = format!(
        "rgba({},{},{},0.55)",
        (fg.red() * 255.0) as u8,
        (fg.green() * 255.0) as u8,
        (fg.blue() * 255.0) as u8,
    );
    // Cyan is the navigation/focus accent; keep it distinct from the green
    // success hue, matching Forge's semantic palette contract.
    let accent = rgba_to_hex(&config.palette[6]);
    // Error color for bad exit codes — use the theme's red (palette 1) so it
    // matches what VTE would render, instead of a hard-coded swatch.
    let err = &config.palette[1];
    let err_hex = rgba_to_hex(err);
    let err_bg = format!(
        "rgba({},{},{},0.18)",
        (err.red() * 255.0) as u8,
        (err.green() * 255.0) as u8,
        (err.blue() * 255.0) as u8,
    );

    // Status-stripe colors derived from the theme palette: green (palette 2) for
    // success, red (palette 1) for failure. Kept semi-transparent so the stripe
    // reads as an accent rather than a hard bar.
    let ok = &config.palette[2];
    let ok_stripe = format!(
        "rgba({},{},{},0.55)",
        (ok.red() * 255.0) as u8,
        (ok.green() * 255.0) as u8,
        (ok.blue() * 255.0) as u8,
    );
    let ok_hex = rgba_to_hex(ok);
    let err_stripe = format!(
        "rgba({},{},{},0.70)",
        (err.red() * 255.0) as u8,
        (err.green() * 255.0) as u8,
        (err.blue() * 255.0) as u8,
    );
    // Cyan distinguishes asynchronous/background output from command success.
    let async_color = &config.palette[6];
    let async_hex = rgba_to_hex(async_color);
    let async_r = (async_color.red() * 255.0) as u8;
    let async_g = (async_color.green() * 255.0) as u8;
    let async_b = (async_color.blue() * 255.0) as u8;
    let async_stripe = format!("rgba({async_r},{async_g},{async_b},0.65)");

    // Per-channel components for the success/error/accent colors, used to build
    // tinted backgrounds and focus glows directly in the CSS template.
    let ok_r = (ok.red() * 255.0) as u8;
    let ok_g = (ok.green() * 255.0) as u8;
    let ok_b = (ok.blue() * 255.0) as u8;
    let err_r = (err.red() * 255.0) as u8;
    let err_g = (err.green() * 255.0) as u8;
    let err_b = (err.blue() * 255.0) as u8;
    // Active focus is navigation state, not command success.
    let acc = &config.palette[6];
    let acc_r = (acc.red() * 255.0) as u8;
    let acc_g = (acc.green() * 255.0) as u8;
    let acc_b = (acc.blue() * 255.0) as u8;

    // Unknown outcomes and the organism's caution state use theme yellow.
    let warn = &config.palette[3];
    let warn_hex = rgba_to_hex(warn);
    let warn_r = (warn.red() * 255.0) as u8;
    let warn_g = (warn.green() * 255.0) as u8;
    let warn_b = (warn.blue() * 255.0) as u8;
    let warn_stripe = format!("rgba({warn_r},{warn_g},{warn_b},0.62)");

    let fg_r = (fg.red() * 255.0) as u8;
    let fg_g = (fg.green() * 255.0) as u8;
    let fg_b = (fg.blue() * 255.0) as u8;

    // Shell Agent cards use the theme's blue so they remain distinct from
    // success/correction accents (palette 2).
    let agent = &config.palette[4];
    let agent_hex = rgba_to_hex(agent);
    let agent_r = (agent.red() * 255.0) as u8;
    let agent_g = (agent.green() * 255.0) as u8;
    let agent_b = (agent.blue() * 255.0) as u8;

    // Slightly different background for finished blocks (3% toward fg)
    let bg_r = (bg.red() * 255.0) as u8;
    let bg_g = (bg.green() * 255.0) as u8;
    let bg_b = (bg.blue() * 255.0) as u8;
    let block_bg_hex = format!(
        "#{:02x}{:02x}{:02x}",
        (bg_r as f32 + (fg_r as f32 - bg_r as f32) * 0.03) as u8,
        (bg_g as f32 + (fg_g as f32 - bg_g as f32) * 0.03) as u8,
        (bg_b as f32 + (fg_b as f32 - bg_b as f32) * 0.03) as u8,
    );

    let font = crate::font::font_description(&config.font_desc, None);
    let font_family = font.family().unwrap_or_else(|| "Monospace".into());
    // Block chrome draws command text through GTK labels, so it needs the same
    // icon fallback the VTE surfaces get; otherwise a prompt's Nerd-Font glyph
    // lands on whichever font fontconfig happens to sort first. The stack also
    // escapes each family, so a quote/backslash in a font name can't break the
    // surrounding CSS string and silently disable the whole stylesheet.
    let font_stack = crate::font::css_font_stack(&font_family, crate::font::icon_family(config));

    let font_size =
        crate::font::effective_font_size_css(&config.font_desc, config.default_font_scale);

    let css = format!(
        r#"
        .block-scroll {{
            background-color: {bg_hex};
        }}
        .block-failure-markers {{
            color: rgba({err_r},{err_g},{err_b},0.90);
        }}
        .block-list {{
            background-color: {bg_hex};
        }}
        .unified-navigation {{
            color: {dim_fg};
            background-color: {block_bg_hex};
            border-bottom: 1px solid rgba({fg_r},{fg_g},{fg_b},0.12);
            padding: 3px 6px;
            font-size: 0.90em;
            transition: background-color 140ms ease, border-color 140ms ease;
        }}
        .unified-navigation.reading {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.10);
            border-bottom-color: rgba({acc_r},{acc_g},{acc_b},0.38);
        }}
        .unified-navigation flowboxchild {{
            padding: 0;
        }}
        .unified-navigation button {{
            color: {fg_hex};
            min-width: 24px;
            min-height: 24px;
            padding: 2px 2px;
            border-radius: 6px;
            border: 1px solid transparent;
            transition: background-color 110ms ease, color 110ms ease, border-color 110ms ease;
        }}
        .unified-navigation button:disabled {{
            color: rgba({fg_r},{fg_g},{fg_b},0.36);
            opacity: 1;
            filter: none;
        }}
        .unified-navigation button:not(:disabled):hover {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.11);
        }}
        .unified-navigation button:not(:disabled):active {{
            background-color: rgba({fg_r},{fg_g},{fg_b},0.18);
        }}
        .unified-navigation button:focus-visible {{
            outline: 2px solid {accent};
            outline-offset: -2px;
        }}
        .unified-navigation button.unified-navigation-live.reading:not(:disabled) {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.09);
            border-color: rgba({acc_r},{acc_g},{acc_b},0.28);
            font-weight: 600;
        }}
        .unified-navigation button.unified-navigation-live.reading:not(:disabled):hover {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.18);
            border-color: rgba({acc_r},{acc_g},{acc_b},0.42);
        }}
        .unified-navigation button.unified-navigation-live.has-unread {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.16);
            border-color: rgba({acc_r},{acc_g},{acc_b},0.42);
            font-weight: 600;
        }}
        .unified-navigation button.unified-navigation-live.has-unread:not(:disabled):hover {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.26);
        }}
        .unified-navigation button.unified-navigation-bookmark {{
            font-weight: 600;
        }}
        .unified-navigation button.unified-navigation-bookmark.bookmarked:not(:disabled) {{
            color: {warn_hex};
            background-color: rgba({warn_r},{warn_g},{warn_b},0.16);
            border-color: rgba({warn_r},{warn_g},{warn_b},0.42);
        }}
        .unified-navigation button.unified-navigation-bookmark.bookmarked:not(:disabled):hover {{
            color: {warn_hex};
            background-color: rgba({warn_r},{warn_g},{warn_b},0.26);
            border-color: rgba({warn_r},{warn_g},{warn_b},0.56);
        }}
        .unified-navigation button.compare-ready:not(:disabled) {{
            color: {accent};
        }}
        .unified-navigation button.compare-ready:not(:disabled):hover {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.16);
            border-color: rgba({acc_r},{acc_g},{acc_b},0.38);
        }}
        .unified-navigation-status {{
            color: {ok_hex};
            background-color: rgba({ok_r},{ok_g},{ok_b},0.12);
            border: 1px solid rgba({ok_r},{ok_g},{ok_b},0.24);
            border-radius: 999px;
            font-weight: 600;
            padding: 1px 8px;
        }}
        .unified-navigation-status.reading {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.10);
            border-color: rgba({fg_r},{fg_g},{fg_b},0.18);
        }}
        .unified-navigation-status.reading.has-unread {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.16);
            border-color: rgba({acc_r},{acc_g},{acc_b},0.38);
        }}
        .unified-navigation-command {{
            font-family: {font_stack};
            font-size: 0.96em;
            color: {fg_hex};
            margin: 0 6px;
        }}
        .block-onboarding {{
            background-color: #141f30;
            border: 1px solid #2b3c55;
            border-radius: 9px;
            padding: 10px 18px;
        }}
        .block-onboarding-title {{
            color: #85afff;
            font-family: "DejaVu Sans", sans-serif;
            font-size: 13px;
            font-weight: bold;
        }}
        .block-onboarding-body {{
            color: #a4b5cd;
            font-family: "DejaVu Sans", sans-serif;
            font-size: 12px;
        }}
        .notice-dock {{
            background-color: {bg_hex};
            border-top: 1px solid rgba({fg_r},{fg_g},{fg_b},0.14);
        }}
        /* The status stripe and the hairline ring are deliberately drawn by two
           DIFFERENT CSS boxes. GTK's cairo renderer falls back to one
           `cairo_pattern_create_mesh` per rounded corner as soon as a rounded
           border has two different colours on adjacent sides (gtkrenderborder.c
           `render_frame_fill` only takes its single-fill path when all four
           colours are equal). A card with a 1px neutral border plus a 3px
           coloured left border hit that path on every repaint, and with the
           whole viewport repainting per frame while a command streams it cost
           roughly half of the streaming wall clock (measured: `seq 1 200000`
           drain 200ms -> 99ms, converged 366ms -> 166ms).

           So the border keeps ONE colour and only the left side has width — the
           stripe — and the ring moves to `outline`, which is its own
           single-colour rounded ring. `outline` does not take part in layout,
           so the 1px the other three border sides used to reserve comes back as
           padding. */
        .block-finished {{
            border-style: solid;
            border-width: 0 0 0 3px;
            border-color: transparent;
            outline-style: solid;
            outline-width: 1px;
            outline-color: rgba({fg_r},{fg_g},{fg_b},0.08);
            outline-offset: -1px;
            /* Bottom padding only: the sides are load-bearing. Horizontal
               padding would narrow the output terminal, and its column count
               comes from that widget's pixel width — so `ls` would wrap
               differently inside a card than it did in the live pane. */
            padding: 1px 1px 5px 0;
            border-radius: 10px;
            background-color: {block_bg_hex};
            min-height: 40px;
            transition: background-color 140ms ease, border-color 140ms ease,
                        outline-color 140ms ease, box-shadow 140ms ease;
        }}
        .block-finished.block-compact {{
            border-radius: 6px;
            min-height: 32px;
            box-shadow: none;
            padding: 1px 1px 2px 0;
        }}
        .block-success {{
            border-color: {ok_stripe};
        }}
        /* Outcome, hover, selection and bookmark are independent states. Keep
           them on separate CSS properties where possible, and spell out the
           combinations that must share `box-shadow` or `background-color`. */
        .block-failed {{
            border-color: {err_stripe};
            background-color: rgba({err_r},{err_g},{err_b},0.11);
        }}
        .block-background {{
            border-color: {async_stripe};
            background-color: rgba({async_r},{async_g},{async_b},0.07);
        }}
        .block-correction, .command-suggestion, .command-review-standalone {{
            border-color: rgba({acc_r},{acc_g},{acc_b},0.85);
            background-color: rgba({acc_r},{acc_g},{acc_b},0.05);
        }}
        .block-integration-notice {{
            border-color: rgba({warn_r},{warn_g},{warn_b},0.85);
            background-color: rgba({warn_r},{warn_g},{warn_b},0.06);
        }}
        .integration-notice-code {{
            color: {accent};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.07);
            border-radius: 6px;
            font-family: {font_stack};
            font-size: 0.92em;
            padding: 6px 10px;
        }}
        .block-agent {{
            border-color: rgba({agent_r},{agent_g},{agent_b},0.85);
            background-color: rgba({agent_r},{agent_g},{agent_b},0.05);
        }}
        .block-organism {{
            border-color: rgba({agent_r},{agent_g},{agent_b},0.70);
            background-color: rgba({agent_r},{agent_g},{agent_b},0.035);
        }}
        .block-organism.organism-active {{
            border-color: rgba({acc_r},{acc_g},{acc_b},0.90);
            background-color: rgba({acc_r},{acc_g},{acc_b},0.07);
        }}
        .block-organism.organism-success {{
            border-color: {ok_stripe};
            background-color: rgba({ok_r},{ok_g},{ok_b},0.08);
        }}
        .block-organism.organism-error {{
            border-color: {err_stripe};
            background-color: rgba({err_r},{err_g},{err_b},0.10);
        }}
        .block-organism.organism-warning {{
            border-color: {warn_stripe};
            background-color: rgba({warn_r},{warn_g},{warn_b},0.07);
        }}
        .organism-sprite {{
            color: {agent_hex};
            font-family: {font_stack};
            font-weight: bold;
        }}
        .organism-live-body {{
            color: {agent_hex};
            background-color: rgba({bg_r},{bg_g},{bg_b},0.80);
            border: 1px solid rgba({agent_r},{agent_g},{agent_b},0.32);
            border-radius: 6px;
            padding: 3px 6px;
            font-family: {font_stack};
            font-size: {font_size};
            font-weight: bold;
        }}
        .organism-live-body.organism-active {{
            color: {accent};
            border-color: rgba({acc_r},{acc_g},{acc_b},0.50);
        }}
        .organism-live-body.organism-success {{
            color: {ok_hex};
            border-color: rgba({ok_r},{ok_g},{ok_b},0.50);
        }}
        .organism-live-body.organism-error {{
            color: {err_hex};
            border-color: rgba({err_r},{err_g},{err_b},0.55);
        }}
        .organism-live-body.organism-warning {{
            color: {warn_hex};
            border-color: rgba({warn_r},{warn_g},{warn_b},0.50);
        }}
        .organism-live-body.organism-greeting-candidate {{
            border-color: rgba({fg_r},{fg_g},{fg_b},0.45);
            transition: none;
        }}
        .organism-sticky-avatar {{
            color: {agent_hex};
            font-family: {font_stack};
            font-weight: bold;
            margin-right: 6px;
        }}
        .organism-sticky-avatar.organism-error {{ color: {err_hex}; }}
        .organism-sticky-avatar.organism-success {{ color: {ok_hex}; }}
        .organism-sticky-avatar.organism-warning {{ color: {warn_hex}; }}
        .organism-title {{
            color: {fg_hex};
            font-weight: bold;
        }}
        .organism-badge, .organism-state {{
            color: {dim_fg};
            font-family: {font_stack};
            font-size: 0.82em;
        }}
        .organism-status {{ color: {fg_hex}; }}
        .organism-error .organism-status {{ color: {err_hex}; }}
        .organism-success .organism-status {{ color: {ok_hex}; }}
        .agent-card-icon {{
            color: {agent_hex};
            font-family: {font_stack};
        }}
        .agent-card-title {{
            color: {fg_hex};
            font-weight: bold;
        }}
        .agent-card-binding {{
            color: {dim_fg};
            font-size: 0.85em;
        }}
        .agent-context-card {{
            padding: 8px 10px;
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.045);
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.12);
            border-radius: 9px;
        }}
        .agent-dashboard {{
            color: {fg_hex};
            background-color: {bg_hex};
        }}
        .agent-overview, .agent-setting-card, .agent-status-card,
        .agent-composer, .agent-transcript-card {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.055);
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.14);
            border-radius: 10px;
        }}
        .agent-overview {{
            padding: 12px;
        }}
        .agent-chip {{
            color: rgba({fg_r},{fg_g},{fg_b},0.78);
            background-color: rgba({fg_r},{fg_g},{fg_b},0.08);
            border-radius: 999px;
            padding: 4px 9px;
            font-size: 0.82em;
        }}
        .agent-safety-chip {{
            color: {ok_hex};
            background-color: rgba({ok_r},{ok_g},{ok_b},0.14);
        }}
        .agent-setting-card {{
            padding: 10px 12px;
        }}
        .agent-status-card {{
            padding: 9px 11px;
        }}
        .agent-status {{
            color: rgba({fg_r},{fg_g},{fg_b},0.78);
        }}
        .agent-status-card progressbar trough {{
            min-height: 4px;
            background-color: rgba({fg_r},{fg_g},{fg_b},0.10);
            border-radius: 999px;
        }}
        .agent-status-card progressbar progress {{
            min-height: 4px;
            background-color: {agent_hex};
            border-radius: 999px;
        }}
        .agent-prompt-status {{
            border-radius: 999px;
            padding: 2px 7px;
            font-size: 0.82em;
        }}
        .agent-prompt-status.agent-prompt-ready {{
            color: {ok_hex};
            background-color: rgba({ok_r},{ok_g},{ok_b},0.10);
        }}
        .agent-prompt-status.agent-prompt-blocked {{
            color: {err_hex};
            background-color: rgba({err_r},{err_g},{err_b},0.10);
        }}
        .assistant-card-icon {{
            color: {accent};
            font-family: {font_stack};
        }}
        .assistant-card-title {{
            color: {fg_hex};
            font-weight: bold;
        }}
        .assistant-card-badge {{
            color: {dim_fg};
            font-size: 0.85em;
        }}
        .assistant-context-chip {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.055);
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.12);
            border-radius: 8px;
            padding: 5px 8px;
            font-size: 0.88em;
        }}
        .assistant-status-row {{
            padding: 5px 0;
        }}
        .assistant-status {{
            color: {dim_fg};
        }}
        .command-review-embedded {{
            background-color: rgba({fg_r},{fg_g},{fg_b},0.055);
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.38);
            border-radius: 10px;
            box-shadow: 0 2px 10px rgba(0,0,0,0.16);
        }}
        .command-review-description {{
            color: {fg_hex};
        }}
        .command-review-risk {{
            color: {dim_fg};
            font-size: 0.9em;
        }}
        .command-review-risk.error {{
            color: {err_hex};
            background-color: rgba(255,100,111,0.10);
            border: 1px solid rgba(255,100,111,0.30);
            border-radius: 6px;
            padding: 4px 8px;
        }}
        .command-review-feedback.error {{
            color: {err_hex};
        }}
        .command-review-feedback {{
            color: {dim_fg};
            font-size: 0.9em;
        }}
        .command-review-entry {{
            font-family: {font_stack};
            font-size: {font_size};
            color: {fg_hex};
            background-color: {bg_hex};
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.20);
            border-radius: 7px;
            padding: 5px 9px;
            transition: border-color 120ms ease, box-shadow 120ms ease;
        }}
        .command-review-entry:focus {{
            border-color: rgba({acc_r},{acc_g},{acc_b},0.82);
            box-shadow: 0 0 0 2px rgba({acc_r},{acc_g},{acc_b},0.22);
        }}
        .command-review-actions {{
            margin-top: 3px;
        }}
        .command-review-secondary {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.08);
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.16);
            border-radius: 6px;
            transition: background-color 110ms ease, border-color 110ms ease, color 110ms ease;
        }}
        .command-review-secondary:hover {{
            background-color: rgba({fg_r},{fg_g},{fg_b},0.16);
            border-color: rgba({fg_r},{fg_g},{fg_b},0.28);
        }}
        .command-review-copied {{
            background-color: #12352e;
            border: 1px solid #2c7a64;
            color: #39dda0;
        }}
        .agent-msg-body {{
            color: {fg_hex};
            font-family: {font_stack};
            font-size: {font_size};
        }}
        .agent-msg-error {{
            color: {err_hex};
        }}
        .agent-proposal-card {{
            padding: 10px;
            color: {fg_hex};
            background-color: {bg_hex};
            border: 1px solid rgba({agent_r},{agent_g},{agent_b},0.48);
            border-radius: 10px;
        }}
        .agent-danger-command {{
            padding: 8px;
            font-family: {font_stack};
            background-color: rgba({err_r},{err_g},{err_b},0.16);
            border-radius: 7px;
        }}
        .agent-composer {{
            padding: 9px;
        }}
        .agent-input {{
            min-height: 34px;
            color: {fg_hex};
            caret-color: {fg_hex};
            background-color: rgba({bg_r},{bg_g},{bg_b},0.62);
            border-color: rgba({fg_r},{fg_g},{fg_b},0.20);
        }}
        .agent-input text {{
            color: {fg_hex};
            caret-color: {fg_hex};
        }}
        .agent-turn-label {{
            color: rgba({fg_r},{fg_g},{fg_b},0.68);
        }}
        .agent-send {{
            min-width: 72px;
            min-height: 34px;
        }}
        .agent-input-hint {{
            color: rgba({fg_r},{fg_g},{fg_b},0.58);
            font-size: 0.82em;
        }}
        .agent-section-label {{
            color: rgba({fg_r},{fg_g},{fg_b},0.62);
            font-size: 0.80em;
            font-weight: bold;
            padding: 7px 9px 5px 9px;
        }}
        /* The shell reported no status. Deliberately not tinted like a failure
           and not striped like a success: nothing is known about the outcome. */
        .block-unknown {{
            border-color: rgba({fg_r},{fg_g},{fg_b},0.35);
        }}
        /* Stopped by the user (Ctrl+C, Ctrl+Z, a closed pipe): neutral, with
           no failure wash, so a session of interrupted TUIs is not a wall of
           red. */
        .block-interrupted {{
            border-color: rgba({fg_r},{fg_g},{fg_b},0.35);
        }}
        .block-hovered {{
            background-color: rgba({fg_r},{fg_g},{fg_b},0.05);
            /* The ring, not the stripe: recolouring three of four border sides
               is exactly the mixed-colour case the mesh fallback exists for. */
            outline-color: rgba({fg_r},{fg_g},{fg_b},0.16);
            box-shadow: 0 4px 14px rgba(0,0,0,0.22);
        }}
        .block-failed.block-hovered {{
            background-color: rgba({err_r},{err_g},{err_b},0.17);
            outline-color: rgba({err_r},{err_g},{err_b},0.34);
        }}
        .block-background.block-hovered {{
            background-color: rgba({async_r},{async_g},{async_b},0.12);
            outline-color: rgba({async_r},{async_g},{async_b},0.28);
        }}
        .block-unknown.block-hovered {{
            outline-color: rgba({warn_r},{warn_g},{warn_b},0.30);
        }}
        .block-interrupted.block-hovered {{
            outline-color: rgba({fg_r},{fg_g},{fg_b},0.22);
        }}
        /* The inset rings are anchored to the PADDING box, which moved one pixel
           outward when the top/right/bottom border became a layout-free
           `outline`. Widen each by that pixel so a selected card keeps the same
           2px band, and the active end its 3px one. */
        .cross-block-text-selected {{
            outline: 2px solid {accent};
            outline-offset: -2px;
        }}
        .block-selected {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.08);
            outline-color: rgba({acc_r},{acc_g},{acc_b},0.48);
            box-shadow: inset 0 0 0 2px rgba({acc_r},{acc_g},{acc_b},0.65);
        }}
        .block-selected.block-selection-active {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.14);
            outline-color: rgba({acc_r},{acc_g},{acc_b},0.92);
            box-shadow: inset 0 0 0 3px {accent}, 0 0 0 1px rgba({acc_r},{acc_g},{acc_b},0.55);
        }}
        .block-selected.block-hovered {{
            box-shadow: inset 0 0 0 2px rgba({acc_r},{acc_g},{acc_b},0.65),
                        0 4px 14px rgba(0,0,0,0.22);
        }}
        .block-selected.block-selection-active.block-hovered {{
            box-shadow: inset 0 0 0 3px {accent},
                        0 0 0 1px rgba({acc_r},{acc_g},{acc_b},0.55),
                        0 4px 14px rgba(0,0,0,0.22);
        }}
        /* Selection uses an accent wash for neutral/success cards, but outcome
           owns the wash of failed/background cards. These pair and triple
           rules make that ownership explicit at every specificity: pointing
           at a selected outcome card deepens its own colour while the inset
           selection ring and hover lift remain independently visible. */
        .block-failed.block-selected {{
            background-color: rgba({err_r},{err_g},{err_b},0.11);
        }}
        .block-background.block-selected {{
            background-color: rgba({async_r},{async_g},{async_b},0.07);
        }}
        .block-failed.block-selected.block-hovered {{
            background-color: rgba({err_r},{err_g},{err_b},0.17);
        }}
        .block-background.block-selected.block-hovered {{
            background-color: rgba({async_r},{async_g},{async_b},0.12);
        }}
        /* Same split as `.block-finished`: one border colour so GTK never builds
           a corner mesh, ring on `outline`, and the layout the removed border
           sides used to contribute given back as padding. This is the card that
           repaints on every frame of a stream, so it is the one that pays. */
        .block-active {{
            border-style: solid;
            border-width: 0 0 0 3px;
            border-color: rgba({acc_r},{acc_g},{acc_b},0.85);
            outline-style: solid;
            outline-width: 1px;
            outline-color: rgba({acc_r},{acc_g},{acc_b},0.32);
            outline-offset: -1px;
            border-radius: 10px;
            margin: 2px 8px;
            padding: 3px 1px 3px 0;
            background-color: {bg_hex};
            box-shadow: 0 2px 8px rgba(0,0,0,0.18);
        }}
        .block-active.block-compact {{
            border-radius: 6px;
            margin: 1px 4px;
            padding: 1px 1px 1px 0;
            box-shadow: none;
        }}
        /* Block mode's alternate screen drops the card's decoration and keeps
           its box. Margin, padding and border width stay exactly those of the
           running card in either density, so entering or leaving the alternate
           screen publishes the same winsize and sends the program no SIGWINCH;
           codex answers even a one-row change by clearing and replaying its
           whole transcript. `.block-fullscreen` below is Unified mode's
           permanent full-bleed holder and must not be reused for this. */
        .block-active.block-alt-screen {{
            border-color: transparent;
            outline-style: none;
            border-radius: 0;
            box-shadow: none;
        }}
        .block-active.block-fullscreen {{
            border: none;
            outline-style: none;
            border-radius: 0;
            margin: 0;
            padding: 0;
            box-shadow: none;
        }}
        /* Chat has its own transcript rhythm and live composer. These rules
           never match unchanged Block or managed-remote Block panes. */
        .chat-mode .block-list {{ background-color: {bg_hex}; }}
        .chat-mode .chat-canvas,
        .chat-mode .chat-composer-viewport {{ background-color: {bg_hex}; }}
        .chat-turn.block-finished {{
            border: none;
            outline: none;
            background-color: transparent;
            box-shadow: none;
        }}
        .chat-turn.block-selected {{
            outline: 1px solid rgba({acc_r},{acc_g},{acc_b},0.85);
            outline-offset: -1px;
        }}
        .chat-command-capsule {{
            margin: 0 0 8px;
            padding: 8px 12px;
            border-radius: 12px;
            background-color: rgba({acc_r},{acc_g},{acc_b},0.24);
        }}
        .chat-command-terminal {{ background-color: transparent; }}
        .chat-mode .chat-output-terminal {{ background-color: transparent; }}
        .chat-result-card {{
            padding: 8px 12px 12px;
            border-radius: 18px 18px 18px 5px;
            background-color: rgba({fg_r},{fg_g},{fg_b},0.045);
            outline: 1px solid rgba({fg_r},{fg_g},{fg_b},0.08);
            outline-offset: -1px;
        }}
        .chat-turn .chat-context {{ margin: 0; }}
        .chat-context .chat-meta-chip {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.08);
            border: none;
            border-radius: 999px;
            font-size: 0.78em;
            padding: 1px 8px;
        }}
        .chat-composer {{
            margin: 4px 8px;
            padding: 3px 1px 3px 3px;
            border-radius: 18px;
            outline: 1px solid rgba({fg_r},{fg_g},{fg_b},0.18);
            outline-offset: -1px;
            background-color: {bg_hex};
            box-shadow: inset 0 1px rgba({fg_r},{fg_g},{fg_b},0.04);
        }}
        .chat-mode .chat-controls {{
            padding: 0 8px;
            border-radius: 0 0 15px 15px;
            background-color: rgba({fg_r},{fg_g},{fg_b},0.025);
        }}
        .chat-shell-icon {{ color: {dim_fg}; }}
        .chat-input-hint {{ color: {dim_fg}; font-size: 0.8em; padding: 4px 0; }}
        .chat-send {{
            min-height: 28px;
            min-width: 28px;
            padding: 0;
            border: none;
            border-radius: 10px;
            background-image: none;
            background-color: {accent};
            color: {bg_hex};
            box-shadow: none;
            margin: 4px 0 4px 6px;
            transition: background-color 120ms ease-out;
        }}
        .chat-send:hover {{
            background-color: mix({accent}, {fg_hex}, 0.15);
        }}
        .chat-send:active {{
            background-color: mix({accent}, {bg_hex}, 0.15);
        }}
        .chat-send:disabled {{
            background-color: rgba({fg_r},{fg_g},{fg_b},0.08);
            color: {dim_fg};
        }}
        .chat-mode .block-active.chat-empty-anchor {{
            min-height: 0;
            margin: 0;
            padding: 0;
            border: none;
            outline: none;
            box-shadow: none;
        }}
        .block-output-scrollbar {{
            min-width: 10px;
            margin: 1px 3px 1px 1px;
            padding: 0;
            background-color: transparent;
        }}
        .block-output-scrollbar trough {{
            min-width: 8px;
            border-radius: 4px;
            background-color: rgba({fg_r},{fg_g},{fg_b},0.06);
        }}
        .block-output-scrollbar slider {{
            min-width: 6px;
            border-radius: 4px;
            background-color: rgba({fg_r},{fg_g},{fg_b},0.38);
        }}
        .block-output-scrollbar slider:hover {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.78);
        }}
        .block-prompt-chevron {{
            color: {accent};
            font-family: {font_stack};
            font-size: {font_size};
            font-weight: bold;
        }}
        .block-chip {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.07);
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.10);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 1px 9px;
        }}
        .block-bookmark-star {{
            color: #e5c07b;
            font-family: {font_stack};
            font-size: 0.82em;
            margin-right: 2px;
        }}
        .block-bookmarked {{
            background-image: linear-gradient(
                to right,
                {warn_hex} 0px,
                {warn_hex} 3px,
                transparent 3px
            );
        }}
        .block-chip-git {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.10);
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.22);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 1px 9px;
        }}
        .block-status-ok {{
            color: {ok_hex};
            background-color: rgba({ok_r},{ok_g},{ok_b},0.16);
            border-radius: 999px;
            min-width: 16px;
            min-height: 16px;
            padding: 1px 5px;
            font-family: {font_stack};
            font-size: 0.82em;
            font-weight: bold;
        }}
        .block-status-bad {{
            color: {err_hex};
            background-color: rgba({err_r},{err_g},{err_b},0.18);
            border-radius: 999px;
            min-width: 16px;
            min-height: 16px;
            padding: 1px 5px;
            font-family: {font_stack};
            font-size: 0.82em;
            font-weight: bold;
        }}
        .block-status-interrupted {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.14);
            border-radius: 999px;
            min-width: 16px;
            min-height: 16px;
            padding: 1px 5px;
            font-family: {font_stack};
            font-size: 0.82em;
            font-weight: bold;
        }}
        .block-status-background {{
            color: {async_hex};
            background-color: rgba({async_r},{async_g},{async_b},0.16);
            border-radius: 999px;
            min-width: 16px;
            min-height: 16px;
            padding: 1px 5px;
            font-family: {font_stack};
            font-size: 0.82em;
            font-weight: bold;
        }}
        .block-status-unknown {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.12);
            border-radius: 999px;
            min-width: 16px;
            min-height: 16px;
            padding: 1px 5px;
            font-family: {font_stack};
            font-size: 0.82em;
            font-weight: bold;
        }}
        .block-lifecycle-chip {{
            color: {warn_hex};
            background-color: rgba({warn_r},{warn_g},{warn_b},0.12);
            border: 1px solid rgba({warn_r},{warn_g},{warn_b},0.35);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 1px 9px;
        }}
        .block-background-chip {{
            color: {async_hex};
            background-color: rgba({async_r},{async_g},{async_b},0.12);
            border: 1px solid rgba({async_r},{async_g},{async_b},0.28);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 1px 9px;
        }}
        .block-action-btn {{
            color: {dim_fg};
            min-width: 24px;
            min-height: 24px;
            padding: 0 4px;
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.9em;
            transition: background-color 120ms ease, color 120ms ease;
        }}
        .block-action-btn:hover {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.12);
        }}
        .block-action-btn:active {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.20);
        }}
        .block-action-active {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.18);
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.34);
        }}
        .block-filter-row {{
            padding: 2px 0;
        }}
        .block-filter-toggle {{
            color: {dim_fg};
            min-width: 26px;
            min-height: 24px;
            padding: 0 4px;
            border-radius: 6px;
            font-family: {font_stack};
            font-size: 0.8em;
            transition: background-color 110ms ease, color 110ms ease;
        }}
        .block-filter-toggle:hover {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.10);
        }}
        .block-filter-toggle:checked {{
            color: {fg_hex};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.35);
        }}
        .block-filter-toggle:focus-visible {{
            outline: 2px solid {accent};
            outline-offset: -2px;
        }}
        .block-filter-status {{
            color: {dim_fg};
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 0 6px;
        }}
        .block-filter-empty {{
            color: {err_hex};
        }}
        .block-header {{
            border-radius: 6px 6px 0 0;
        }}
        .block-command-canvas .block-reference-live-command {{
            font-family: {font_stack};
            font-size: {font_size};
        }}
        .block-context {{
            margin: 0 8px 2px 12px;
        }}
        .block-compact .block-context {{
            margin: 0 6px 2px 8px;
        }}
        .block-context > flowboxchild {{
            padding: 0;
            min-width: 0;
        }}
        .block-action-btn:focus-visible, .block-collapse-btn:focus-visible {{
            outline: 2px solid {accent};
            outline-offset: 1px;
        }}
        .block-header-label {{
            color: {dim_fg};
            font-size: 0.85em;
        }}
        .block-review-shelf {{
            margin: 2px 8px 6px;
            border-radius: 8px;
            background: alpha({accent}, 0.10);
            color: {accent};
        }}
        .block-review-shelf button {{
            padding: 6px 10px;
            min-height: 24px;
        }}
        .block-selection-hint {{
            color: {accent};
            font-family: {font_stack};
            font-size: 0.76em;
            padding: 0 4px;
        }}
        .block-collapse-btn {{
            color: {dim_fg};
            font-family: {font_stack};
            font-size: 0.8em;
            min-width: 24px;
            min-height: 24px;
            padding: 0;
            border-radius: 999px;
            transition: background-color 120ms ease, color 120ms ease;
        }}
        .block-collapse-btn:hover {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.12);
        }}
        .block-collapse-btn:active {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.20);
        }}
        .block-output-summary {{
            color: {dim_fg};
            font-family: {font_stack};
            font-size: 0.82em;
            padding: 2px 4px;
            border-radius: 5px;
            transition: background-color 110ms ease, color 110ms ease;
        }}
        .block-output-notice {{
            color: {dim_fg};
            font-family: {font_stack};
            font-size: 0.82em;
            font-style: italic;
            padding: 2px 4px;
        }}
        .block-output-summary:hover {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.12);
        }}
        .block-prompt {{
            color: {dim_fg};
            font-family: {font_stack};
            font-size: {font_size};
            line-height: 1.0;
            margin: 0;
        }}
        .block-cmd {{
            color: {fg_hex};
            font-family: {font_stack};
            font-size: {font_size};
            padding: 0;
            line-height: 1.0;
            margin: 0;
            min-height: 0;
        }}
        .block-cmd-active {{
            color: {fg_hex};
            font-family: {font_stack};
            font-size: {font_size};
            padding: 0;
            line-height: 1.0;
            margin: 0;
            min-height: 0;
            background-color: {bg_hex};
            caret-color: {fg_hex};
        }}
        .block-cmd-active text {{
            background-color: {bg_hex};
            caret-color: {fg_hex};
        }}
        .block-cmd-active text selection {{
            background-color: transparent;
        }}
        .block-cmd-finished {{
            color: {fg_hex};
            font-family: {font_stack};
            font-size: {font_size};
            padding: 0;
            line-height: 1.0;
            margin: 0;
            min-height: 0;
            background-color: {bg_hex};
        }}
        .block-cmd-finished text {{
            background-color: {bg_hex};
        }}
        .block-exit-bad {{
            color: {err_hex};
            background-color: {err_bg};
            border: 1px solid rgba({err_r},{err_g},{err_b},0.35);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            font-weight: bold;
            padding: 1px 8px;
        }}
        .block-exit-interrupted {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.10);
            border: 1px solid rgba({fg_r},{fg_g},{fg_b},0.22);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 1px 8px;
        }}
        .block-meta-badge {{
            color: {dim_fg};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.08);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.78em;
            padding: 1px 8px;
        }}
        .block-running-label {{
            color: {dim_fg};
            font-size: 0.85em;
            padding-right: 8px;
        }}
        .block-output {{
            background-color: {bg_hex};
            color: {fg_hex};
            font-family: {font_stack};
            font-size: {font_size};
            min-height: 0;
            line-height: 1.0;
            padding: 0;
            margin: 0;
        }}
        .block-output-static {{
            padding-left: 0;
            padding-right: 0;
        }}
        .block-show-more {{
            color: {accent};
            background-color: rgba({acc_r},{acc_g},{acc_b},0.10);
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.25);
            border-radius: 999px;
            margin-left: 12px;
            margin-top: 6px;
            margin-bottom: 4px;
            font-size: 0.82em;
            padding: 2px 12px;
            transition: background-color 120ms ease;
        }}
        .block-show-more:hover {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.18);
        }}
        .block-show-more:active {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.26);
        }}
        .block-show-more:focus-visible {{
            outline: 2px solid {accent};
            outline-offset: 1px;
        }}
        .jump-bottom-fab {{
            color: {bg_hex};
            background-color: {accent};
            background-image: none;
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.55);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.92em;
            font-weight: bold;
            min-width: 18px;
            min-height: 18px;
            padding: 6px 12px;
            box-shadow: 0 4px 14px rgba(0,0,0,0.35);
            transition: background-color 120ms ease, box-shadow 120ms ease;
        }}
        .jump-bottom-fab:hover {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.85);
            box-shadow: 0 6px 18px rgba(0,0,0,0.45);
        }}
        .jump-bottom-fab:active {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.72);
        }}
        .jump-bottom-fab:focus-visible {{
            outline: 2px solid {fg_hex};
            outline-offset: 2px;
        }}
        .sticky-running-header {{
            background-color: {block_bg_hex};
            border-bottom: 1px solid rgba({acc_r},{acc_g},{acc_b},0.45);
            box-shadow: 0 3px 10px rgba(0,0,0,0.30);
            padding: 6px 14px;
        }}
        .sticky-running-label {{
            color: {accent};
            font-family: {font_stack};
            font-size: 0.92em;
            font-weight: bold;
        }}
        .sticky-header-control {{
            color: {dim_fg};
            min-width: 22px;
            min-height: 22px;
            padding: 0 4px;
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.82em;
            transition: background-color 110ms ease, color 110ms ease;
        }}
        .sticky-header-control:hover {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.12);
        }}
        .sticky-header-control:active {{
            color: {fg_hex};
            background-color: rgba({fg_r},{fg_g},{fg_b},0.20);
        }}
        .sticky-header-control:focus-visible {{
            outline: 2px solid {accent};
            outline-offset: 1px;
        }}
        .sticky-running-header.sticky-minimized {{
            padding: 2px 8px;
            background-color: rgba({bg_r},{bg_g},{bg_b},0.92);
            box-shadow: 0 1px 4px rgba(0,0,0,0.24);
        }}
        .block-action-box {{
            transition: opacity 120ms ease;
        }}
        .running-pill {{
            background-color: rgba({bg_r},{bg_g},{bg_b},0.94);
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.45);
            border-radius: 999px;
            padding: 2px 4px 2px 12px;
            box-shadow: 0 3px 10px rgba(0,0,0,0.30);
        }}
        .running-pill-icon {{
            color: {accent};
        }}
        .feed-hold-badge {{
            color: {bg_hex};
            background-color: {accent};
            background-image: none;
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.55);
            border-radius: 999px;
            font-family: {font_stack};
            font-size: 0.85em;
            font-weight: bold;
            padding: 4px 12px;
            box-shadow: 0 4px 14px rgba(0,0,0,0.35);
        }}

        /* The transcript is one surface, not a stack of elevated panels.
           Keep every box metric unchanged: native terminal columns, alternate
           screen winsize, retained measurements and pointer mapping depend on
           them. Outcome stripes/washes and bookmark images remain independent;
           only selection gets a ring, never a pointer-driven drop shadow. */
        .block-list .block-finished {{
            border-radius: 0;
        }}
        .block-list .block-active {{
            border-radius: 0;
            outline-color: transparent;
            box-shadow: none;
        }}
        .block-list .block-finished:not(.block-selected) {{
            box-shadow: none;
        }}
        .block-list .block-finished:not(.block-selected):not(.block-hovered):not(.cross-block-text-selected) {{
            outline-color: transparent;
        }}
        .block-list .block-finished:not(.block-failed):not(.block-background):not(.block-selected):not(.block-hovered) {{
            background-color: transparent;
        }}
        .block-list .block-finished.block-selected {{
            box-shadow: inset 0 0 0 2px rgba({acc_r},{acc_g},{acc_b},0.65);
        }}
        .block-list .block-finished.block-selected.block-selection-active {{
            box-shadow: inset 0 0 0 3px {accent};
        }}
        /* A focused editor and its actions read as one surface. This wash
           changes paint only: terminal columns and footer height stay fixed. */
        .chat-mode .chat-composer:focus-within .chat-controls {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.08);
        }}
        .chat-mode .chat-composer:focus-within {{
            outline: 2px solid rgba({acc_r},{acc_g},{acc_b},0.55);
            outline-offset: -2px;
        }}

        /* A Codex reader sits above a live, changing terminal. Keep every
           exposed area opaque, including gaps and the activity header. */
        .codex-surface, .codex-surface .view, .codex-surface viewport,
        .codex-surface textview, .codex-surface textview text,
        .codex-surface entry, .codex-surface .card {{
            color: {fg_hex};
            background-color: {bg_hex};
        }}
        .codex-surface label {{ color: {fg_hex}; }}
        .codex-surface .heading {{ color: {accent}; font-weight: 600; }}
        .codex-surface popover.codex-directory > contents,
        .codex-surface popover.codex-directory > arrow,
        .codex-surface .codex-scope popover > contents,
        .codex-surface .codex-scope popover > arrow,
        .codex-surface .codex-scope listview,
        .codex-surface .codex-directory list {{
            background: {block_bg_hex};
            color: {fg_hex};
            border-color: rgba({acc_r},{acc_g},{acc_b},0.32);
        }}
        .codex-surface .codex-directory row:hover, .codex-surface .codex-scope row:hover {{
            background: rgba({acc_r},{acc_g},{acc_b},0.14);
        }}
        .codex-surface .codex-directory row:selected, .codex-surface .codex-scope row:selected {{
            background: rgba({acc_r},{acc_g},{acc_b},0.22);
            box-shadow: inset 3px 0 {accent};
        }}
        .codex-surface .codex-directory row:focus-visible, .codex-surface .codex-scope row:focus-visible {{
            outline: 1px solid {accent};
            outline-offset: -1px;
        }}
        .codex-surface .codex-toolbar, .codex-surface .codex-prompt {{
            padding: 9px 16px;
            background-color: {block_bg_hex};
        }}
        .codex-surface .codex-prompt {{
            border-top: 1px solid rgba({acc_r},{acc_g},{acc_b},0.28);
        }}
        .codex-surface .codex-user {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.16);
            border-radius: 14px;
            padding: 10px 14px;
        }}
        .codex-surface .codex-details {{
            padding: 8px 14px;
            background-color: {block_bg_hex};
            border-radius: 8px;
        }}
        .codex-surface .codex-plan {{
            padding: 8px 12px;
            background-color: {block_bg_hex};
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.28);
            border-radius: 8px;
        }}
        .codex-surface .codex-reasoning {{
            padding: 4px 10px;
            border-left: 2px solid rgba({acc_r},{acc_g},{acc_b},0.65);
            font-style: italic;
            opacity: 0.82;
        }}
        .codex-surface .codex-code-block {{
            padding: 8px 12px;
            background-color: {block_bg_hex};
            border: 1px solid rgba({acc_r},{acc_g},{acc_b},0.22);
            border-radius: 8px;
        }}
        .codex-surface .codex-quote {{
            padding: 4px 10px;
            border-left: 3px solid rgba({acc_r},{acc_g},{acc_b},0.45);
            opacity: 0.88;
        }}
        .codex-surface .codex-approval {{
            padding: 10px 14px;
            border: 1px solid rgba(203,155,66,0.75);
            border-radius: 10px;
            background-color: {block_bg_hex};
        }}
        .codex-surface .codex-chip {{
            padding: 2px 8px;
            min-height: 24px;
            font-size: 12px;
        }}
        .codex-surface .codex-badge {{
            padding: 2px 8px;
            border-radius: 999px;
            background-color: rgba({acc_r},{acc_g},{acc_b},0.16);
            font-size: 12px;
        }}
        .codex-surface button:not(.suggested-action):not(.destructive-action) {{
            background: rgba({acc_r},{acc_g},{acc_b},0.10);
            color: {fg_hex};
            border-radius: 8px;
        }}
        .codex-surface button:hover {{
            background-color: rgba({acc_r},{acc_g},{acc_b},0.23);
        }}
        "#,
    );

    css
}

pub(crate) fn install_block_css(config: &Config) {
    let css = block_css(config);

    thread_local! {
        static BLOCK_CSS_PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    }

    let provider = gtk::CssProvider::new();
    provider.load_from_string(&css);
    let Some(display) = gtk::gdk::Display::default() else {
        // No display (headless / CI). Nothing to style.
        return;
    };

    BLOCK_CSS_PROVIDER.with(|cell| {
        let mut prev = cell.borrow_mut();
        if let Some(old) = prev.take() {
            gtk::style_context_remove_provider_for_display(&display, &old);
        }
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        *prev = Some(provider);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_focus_wash_is_paint_only_and_preserves_the_focus_ring() {
        let css = block_css(&Config::safe_defaults());
        let wash = rule_body(
            &css,
            ".chat-mode .chat-composer:focus-within .chat-controls",
        );
        assert!(wash.contains("background-color: rgba("));
        for geometry in ["margin", "padding", "border", "min-", "font-"] {
            assert!(
                !wash.contains(geometry),
                "focus must not move the input: {wash}"
            );
        }
        assert!(rule_body(&css, ".chat-mode .chat-composer:focus-within")
            .contains("outline: 2px solid"));
    }

    #[test]
    fn continuous_surface_preserves_geometry_outcomes_and_selection() {
        let css = block_css(&crate::config::Config::safe_defaults());
        for selector in [
            ".block-list .block-finished",
            ".block-list .block-active",
            ".block-list .block-finished:not(.block-selected)",
            ".block-list .block-finished.block-selected",
            ".block-list .block-finished.block-selected.block-selection-active",
        ] {
            let rule = rule_body(&css, selector);
            for property in ["margin:", "padding:", "border-width:", "min-height:"] {
                assert!(!rule.contains(property), "{selector} changed {property}");
            }
            assert!(
                !rule.contains("0 4px 14px"),
                "no hover elevation: {selector}"
            );
        }
        assert!(rule_body(&css, ".block-list .block-finished").contains("border-radius: 0;"));
        assert!(rule_body(&css, ".block-list .block-finished:not(.block-failed):not(.block-background):not(.block-selected):not(.block-hovered)")
            .contains("background-color: transparent;"));
        assert!(
            rule_body(&css, ".block-list .block-finished.block-selected")
                .contains("box-shadow: inset 0 0 0 2px")
        );
        assert!(rule_body(
            &css,
            ".block-list .block-finished.block-selected.block-selection-active"
        )
        .contains("box-shadow: inset 0 0 0 3px"));
        assert!(rule_body(&css, ".chat-mode .chat-composer:focus-within")
            .contains("outline: 2px solid"));
    }

    #[test]
    fn chat_command_and_output_have_distinct_rounded_surfaces() {
        let css = block_css(&Config::safe_defaults());
        let command = rule_body(&css, ".chat-command-capsule");
        let result = rule_body(&css, ".chat-result-card");
        assert!(command.contains("border-radius: 12px;"));
        assert!(result.contains("border-radius: 18px 18px 18px 5px;"));
        assert!(result.contains("background-color: rgba("));
        assert!(rule_body(&css, ".chat-composer").contains("border-radius: 18px;"));
        assert!(command.contains("padding: 8px 12px;"));
        assert!(command.contains("margin: 0 0 8px;"));
        assert!(result.contains("padding: 8px 12px 12px;"));
    }

    #[test]
    fn block_text_uses_the_same_fractional_size_and_units_as_window_text() {
        let mut config = Config::safe_defaults();
        for (desc, scale, expected) in [
            ("Monospace Bold 12.5", 1.2, "font-size: 15pt;"),
            ("Monospace 17px", 1.5, "font-size: 25.5px;"),
        ] {
            config.font_desc = desc.into();
            config.default_font_scale = scale;
            let css = block_css(&config);
            assert!(rule_body(&css, ".block-cmd").contains(expected));
            assert!(rule_body(&css, ".block-prompt").contains(expected));
            assert!(crate::font::window_font_css(&config).contains(expected));
        }
    }

    #[test]
    fn active_card_seams_and_height_budget_match_finished_cards() {
        let css = block_css(&crate::config::Config::safe_defaults());
        let normal = rule_body(&css, ".block-active");
        let compact = rule_body(&css, ".block-active.block-compact");
        assert!(normal.contains("margin: 2px 8px;"));
        assert!(compact.contains("margin: 1px 4px;"));
        assert!(normal.contains("padding: 3px 1px 3px 0;"));
        assert_eq!(super::BLOCK_ACTIVE_VCHROME_PX, 2 * 2 + 2 * 3);
        assert_eq!(super::BLOCK_ACTIVE_COMPACT_VCHROME_PX, 2 + 2);
    }

    fn rule_body<'a>(css: &'a str, selector: &str) -> &'a str {
        let marker = format!("{selector} {{");
        let start = css
            .find(&marker)
            .unwrap_or_else(|| panic!("missing CSS selector {selector}"))
            + marker.len();
        let end = css[start..]
            .find('}')
            .unwrap_or_else(|| panic!("unterminated CSS selector {selector}"));
        &css[start..start + end]
    }

    /// `CssProvider::load_from_string` reports a syntax error through a signal
    /// and can retain only the rules before it. Pin the real GTK parser, not
    /// just the string structure asserted by the tests below.
    #[test]
    #[ignore = "requires DISPLAY"]
    fn the_generated_stylesheet_parses_without_error() {
        use std::cell::RefCell as StdRefCell;
        use std::rc::Rc;

        gtk::init().expect("gtk init");
        let config = Config::safe_defaults();
        let errors: Rc<StdRefCell<Vec<String>>> = Rc::new(StdRefCell::new(Vec::new()));
        let provider = gtk::CssProvider::new();
        {
            let errors = errors.clone();
            provider.connect_parsing_error(move |_, section, error| {
                errors
                    .borrow_mut()
                    .push(format!("{}: {error}", section.to_str()));
            });
        }
        provider.load_from_string(&block_css(&config));
        let errors = errors.borrow();
        assert!(errors.is_empty(), "stylesheet parse errors: {errors:?}");
    }

    #[test]
    fn independent_card_states_do_not_overwrite_each_other() {
        let config = Config::safe_defaults();
        let css = block_css(&config);

        // A bookmark can coexist with hover and selection because it no
        // longer competes for their single `box-shadow` property.
        let bookmarked = rule_body(&css, ".block-bookmarked");
        assert!(bookmarked.contains("background-image"));
        assert!(!bookmarked.contains("box-shadow"));

        // Outcome stripes belong to the border. Their washes are restated at
        // hover specificity instead of being replaced by the neutral hover.
        for (outcome, hovered) in [
            (".block-failed", ".block-failed.block-hovered"),
            (".block-background", ".block-background.block-hovered"),
        ] {
            let outcome_body = rule_body(&css, outcome);
            let hovered_body = rule_body(&css, hovered);
            assert!(outcome_body.contains("background-color"));
            assert!(!outcome_body.contains("box-shadow"));
            assert!(
                hovered_body.contains("background-color"),
                "{hovered} must preserve its outcome wash"
            );
        }

        // Hovered selections keep both the inset selection ring and the
        // ordinary hover elevation.
        for selector in [
            ".block-selected.block-hovered",
            ".block-selected.block-selection-active.block-hovered",
        ] {
            let body = rule_body(&css, selector);
            assert!(
                body.contains("inset") && body.contains("14px"),
                "{selector} must carry both selection and hover shadows: {body}"
            );
        }

        // Selection is a ring, not a replacement status stripe. All four
        // outcomes therefore keep the border colour they own above.
        for selector in [".block-selected", ".block-selected.block-selection-active"] {
            let body = rule_body(&css, selector);
            assert!(
                !body.contains("border-color"),
                "{selector} must not overwrite the outcome stripe: {body}"
            );
        }

        // Failed/background washes survive selection, and hover deepens that
        // same outcome rather than falling back to either neutral hover or the
        // selection accent. The triple is required because the two pair rules
        // otherwise tie on specificity.
        for (selected, selected_hovered) in [
            (
                ".block-failed.block-selected",
                ".block-failed.block-selected.block-hovered",
            ),
            (
                ".block-background.block-selected",
                ".block-background.block-selected.block-hovered",
            ),
        ] {
            let selected_body = rule_body(&css, selected);
            let selected_hovered_body = rule_body(&css, selected_hovered);
            assert!(
                selected_body.contains("background-color"),
                "{selected} must retain its outcome wash: {selected_body}"
            );
            assert!(
                selected_hovered_body.contains("background-color"),
                "{selected_hovered} must retain its hovered outcome wash: {selected_hovered_body}"
            );
        }
    }

    /// Every property the rule body declares, by name.
    fn declared_properties(body: &str) -> Vec<&str> {
        body.split(';')
            .filter_map(|decl| decl.split_once(':'))
            .map(|(name, _)| name.trim())
            .filter(|name| !name.is_empty() && !name.starts_with("/*"))
            .collect()
    }

    #[test]
    fn the_alt_screen_card_keeps_the_running_cards_box() {
        let config = Config::safe_defaults();
        let css = block_css(&config);
        let body = rule_body(&css, ".block-active.block-alt-screen");
        let properties = declared_properties(body);
        assert!(
            properties.contains(&"border-color") && properties.contains(&"box-shadow"),
            "the alt-screen card must still drop the decoration: {body}"
        );
        // Anything that moves the content box changes the grid, and the grid
        // is the winsize: codex replays its transcript on every change.
        for property in &properties {
            let moves_the_box = property.starts_with("margin")
                || property.starts_with("padding")
                || *property == "border"
                || property.starts_with("border-width")
                || (property.starts_with("border-") && property.ends_with("-width"))
                || property.starts_with("min-")
                || *property == "outline-offset";
            assert!(
                !moves_the_box,
                "`.block-active.block-alt-screen` must not declare `{property}`: {body}"
            );
        }
        // Unified's permanent full-bleed holder keeps its own rule.
        let fullscreen = rule_body(&css, ".block-active.block-fullscreen");
        assert!(fullscreen.contains("margin: 0") && fullscreen.contains("padding: 0"));
    }

    fn test_root(label: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("anvil-git-chip-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn git_branch_is_bounded_and_visual_controls_are_made_visible() {
        let root = test_root("branch");
        let repo = root.join("repo");
        let git = repo.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let branch = format!(
            "safe\u{202e}\u{200b}{}",
            "界".repeat(MAX_BRANCH_DISPLAY_CHARS + 10)
        );
        std::fs::write(git.join("HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();

        let display = git_branch_uncached(repo.to_str().unwrap()).unwrap();
        assert!(!display.contains('\u{202e}'));
        assert!(!display.contains('\u{200b}'));
        assert!(display.contains("��"));
        assert!(display.ends_with('…'));
        assert_eq!(display.chars().count(), MAX_BRANCH_DISPLAY_CHARS + 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_worktree_pointer_is_bounded_and_resolves_relative_path() {
        let root = test_root("worktree");
        let repo = root.join("repo");
        let real = root.join("real-git");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&real).unwrap();
        std::fs::write(repo.join(".git"), "gitdir: ../real-git\n").unwrap();
        std::fs::write(real.join("HEAD"), "ref: refs/heads/worktree\n").unwrap();
        assert_eq!(
            git_branch_uncached(repo.to_str().unwrap()).as_deref(),
            Some("worktree")
        );

        let oversized = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(repo.join(".git"))
            .unwrap();
        oversized.set_len(MAX_GIT_POINTER_BYTES + 1).unwrap();
        assert!(git_branch_uncached(repo.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_head_locator_observes_branch_switch_without_another_walk() {
        let root = test_root("fresh-head");
        let repo = root.join("repo");
        let git = repo.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let head = git.join("HEAD");
        std::fs::write(&head, "ref: refs/heads/first\n").unwrap();
        let cwd = repo.to_str().unwrap();
        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        GIT_BRANCH_WALKS.with(|walks| walks.set(0));
        let now = Instant::now();

        assert_eq!(git_branch_for_at(cwd, now).as_deref(), Some("first"));
        std::fs::write(&head, "ref: refs/heads/second\n").unwrap();
        for _ in 0..200 {
            assert_eq!(git_branch_for_at(cwd, now).as_deref(), Some("second"));
        }
        assert_eq!(GIT_BRANCH_WALKS.with(std::cell::Cell::get), 1);

        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_worktree_locator_is_evicted_and_resolved_once() {
        let root = test_root("worktree-repoint");
        let worktree = root.join("worktree");
        let first_git = root.join("first-git");
        let second_git = root.join("second-git");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&first_git).unwrap();
        std::fs::create_dir_all(&second_git).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: ../first-git\n").unwrap();
        std::fs::write(first_git.join("HEAD"), "ref: refs/heads/first\n").unwrap();
        std::fs::write(second_git.join("HEAD"), "ref: refs/heads/second\n").unwrap();
        let cwd = worktree.to_str().unwrap();
        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        GIT_BRANCH_WALKS.with(|walks| walks.set(0));
        let now = Instant::now();

        assert_eq!(git_branch_for_at(cwd, now).as_deref(), Some("first"));
        std::fs::write(worktree.join(".git"), "gitdir: ../second-git\n").unwrap();
        std::fs::remove_file(first_git.join("HEAD")).unwrap();
        assert_eq!(git_branch_for_at(cwd, now).as_deref(), Some("second"));
        assert_eq!(GIT_BRANCH_WALKS.with(std::cell::Cell::get), 2);

        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn negative_locator_cache_hits_then_expires_without_sleeping() {
        // `/proc/self` has no repository marker in its ancestor chain. Avoid a
        // temp directory here: another test process may intentionally create
        // `/tmp/.git` while probing hostile metadata.
        let cwd = "/proc/self";
        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        GIT_BRANCH_WALKS.with(|walks| walks.set(0));
        let now = Instant::now();

        assert_eq!(git_branch_for_at(cwd, now), None);
        assert_eq!(
            git_branch_for_at(cwd, now + Duration::from_millis(199)),
            None
        );
        assert_eq!(GIT_BRANCH_WALKS.with(std::cell::Cell::get), 1);

        assert_eq!(git_branch_for_at(cwd, now + GIT_NEGATIVE_CACHE_TTL), None);
        assert_eq!(GIT_BRANCH_WALKS.with(std::cell::Cell::get), 2);

        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
    }

    #[test]
    fn git_locator_cache_is_bounded_to_64_working_directories() {
        let root = test_root("locator-capacity");
        let git = root.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        let now = Instant::now();
        let mut cwds = Vec::new();

        for index in 0..=GIT_BRANCH_CACHE_ENTRIES {
            let cwd = root.join(format!("dir-{index}"));
            std::fs::create_dir(&cwd).unwrap();
            let cwd = cwd.to_string_lossy().into_owned();
            assert_eq!(git_branch_for_at(&cwd, now).as_deref(), Some("main"));
            cwds.push(cwd);
        }

        GIT_BRANCH_CACHE.with(|cache| {
            let cache = cache.borrow();
            assert_eq!(cache.entries.len(), GIT_BRANCH_CACHE_ENTRIES);
            assert!(!cache.entries.iter().any(|(cwd, _)| cwd == &cwds[0]));
            assert!(cache.entries.iter().any(|(cwd, _)| cwd == &cwds[1]));
        });

        GIT_BRANCH_CACHE.with(|cache| cache.borrow_mut().clear());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_metadata_reader_rejects_oversized_and_linked_files() {
        let root = test_root("metadata");
        let git = root.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let head = git.join("HEAD");
        std::fs::write(&head, vec![b'x'; MAX_GIT_POINTER_BYTES as usize + 1]).unwrap();
        assert_eq!(git_branch_uncached(root.to_str().unwrap()), None);

        #[cfg(unix)]
        {
            let target = root.join("target");
            std::fs::write(&target, "ref: refs/heads/linked\n").unwrap();
            std::fs::remove_file(&head).unwrap();
            std::os::unix::fs::symlink(&target, &head).unwrap();
            assert_eq!(git_branch_uncached(root.to_str().unwrap()), None);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn git_head_fifo_is_rejected_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let root = test_root("fifo");
        let repo = root.join("repo");
        let git = repo.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let head = git.join("HEAD");
        let head_c = CString::new(head.as_os_str().as_bytes()).unwrap();
        // SAFETY: head_c is a live NUL-terminated pathname for this call.
        assert_eq!(unsafe { nix::libc::mkfifo(head_c.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        assert!(git_branch_uncached(repo.to_str().unwrap()).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn shorten_path_requires_a_whole_home_component() {
        let home = Some(::std::path::Path::new("/home/al"));
        assert_eq!(shorten_path_with_home("/home/al", home), "~");
        assert_eq!(
            shorten_path_with_home("/home/al/project", home),
            "~/project"
        );
        assert_eq!(
            shorten_path_with_home("/home/alex/project", home),
            "/home/alex/project"
        );
    }

    #[test]
    fn shorten_path_handles_unicode_root_and_missing_home() {
        assert_eq!(
            shorten_path_with_home("/用户/林/project", Some(::std::path::Path::new("/用户/林"))),
            "~/project"
        );
        assert_eq!(
            shorten_path_with_home(
                "/用户/林檎/project",
                Some(::std::path::Path::new("/用户/林"))
            ),
            "/用户/林檎/project"
        );
        assert_eq!(
            shorten_path_with_home("/", Some(::std::path::Path::new("/"))),
            "~"
        );
        assert_eq!(
            shorten_path_with_home("/etc/config", Some(::std::path::Path::new("/"))),
            "~/etc/config"
        );
        assert_eq!(
            shorten_path_with_home("/home/al/project", None),
            "/home/al/project"
        );
        assert_eq!(
            shorten_path_with_home("/home/al/project", Some(::std::path::Path::new(""))),
            "/home/al/project"
        );
        assert_eq!(shorten_path_with_home("/a/b/c/d", None), "…/c/d");
    }

    #[test]
    fn unified_navigation_css_states_and_theme_cohesion() {
        let config = Config::safe_defaults();
        let css = block_css(&config);

        let disabled = rule_body(&css, ".unified-navigation button:disabled");
        assert!(disabled.contains("opacity: 1") && disabled.contains("filter: none"));

        let hover = rule_body(&css, ".unified-navigation button:not(:disabled):hover");
        assert!(hover.contains("background-color"));
        let active = rule_body(&css, ".unified-navigation button:not(:disabled):active");
        assert!(active.contains("background-color"));

        let focus = rule_body(&css, ".unified-navigation button:focus-visible");
        assert!(focus.contains("outline: 2px solid") && focus.contains("outline-offset: -2px"));

        let bookmarked = rule_body(
            &css,
            ".unified-navigation button.unified-navigation-bookmark.bookmarked:not(:disabled)",
        );
        assert!(
            bookmarked.contains(&rgba_to_hex(&config.palette[3]))
                && bookmarked.contains("background-color")
                && bookmarked.contains("border-color")
        );
        let bookmarked_hover = rule_body(
            &css,
            ".unified-navigation button.unified-navigation-bookmark.bookmarked:not(:disabled):hover",
        );
        assert!(bookmarked_hover.contains("background-color"));

        let live_reading = rule_body(
            &css,
            ".unified-navigation button.unified-navigation-live.reading:not(:disabled)",
        );
        assert!(live_reading.contains("background-color") && live_reading.contains("border-color"));

        let compare_hover = rule_body(
            &css,
            ".unified-navigation button.compare-ready:not(:disabled):hover",
        );
        assert!(
            compare_hover.contains("background-color") && compare_hover.contains("border-color")
        );

        let shell_css = include_str!("../workspace_shell.css");
        assert!(shell_css
            .contains(".workspace-center.unified-workspace searchbar button:focus-visible"));
        assert!(shell_css.contains(".workspace-center.unified-workspace searchbar button:disabled"));
        assert!(shell_css.contains(
            ".workspace-center.unified-workspace .shell-block-composer button:focus-visible"
        ));

        let popups_css = include_str!("../workspace_popups.css");
        assert!(popups_css.contains(
            "window.anvil-font-sync .workspace-center.unified-workspace popover button:focus-visible"
        ));
        assert!(popups_css.contains("outline:2px solid #4199ff"));
        assert!(popups_css.contains(".workspace-dialog .card"));
        assert!(popups_css.contains(".workspace-dialog .block-status-ok"));
        assert!(popups_css.contains(".workspace-dialog .block-status-bad"));
        assert!(popups_css.contains(".workspace-dialog .block-status-interrupted"));
        assert!(popups_css.contains(".workspace-dialog button.dialog-bookmark-active"));
        assert!(popups_css.contains(".workspace-dialog togglebutton:checked"));

        let palette_css = include_str!("../terminal_palette.css");
        assert!(palette_css.contains(".workspace-center .unified-navigation.reading"));
        assert!(palette_css
            .contains(".workspace-center .unified-navigation .unified-navigation-status.reading"));
        assert!(palette_css.contains(
            ".workspace-center .unified-navigation button.unified-navigation-live.reading:not(:disabled)"
        ));
        assert!(palette_css
            .contains(".workspace-center .unified-navigation button:not(:disabled):hover"));
    }
}
