//! Confirmation-first, nonexecuting local source preview. Unknown live VTE
//! ownership remains with the application; source text never opens an editor.
use crate::find_input::FindInput;
use crate::local_preview_content::{
    self as reader, read_confirmed as read_exact, Content as PreviewContent,
    LocatedContent as LoadedPreview,
};
use crate::local_reference::SourcePosition;
use crate::preview_navigation::{match_background, ImageZoom, Occurrence, SourceMatches};
use crate::preview_syntax::{
    extract_outline, format_byte_size, parse_markdown_blocks, parse_markdown_inlines,
    tokenize_line_stateful, Language, LineLexState, MdBlock, MdInline, OutlineItem, TokenKind,
};
use crate::{local_preview_file, local_reference};
use gtk4::gdk::{Key, ModifierType};
use gtk4::prelude::*;
use jterm_core::link::SourceLocation;
use relm4::gtk as gtk4;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
#[cfg(anvil_legacy_renderer)]
use vte4::{prelude::TerminalExtManual, TerminalExt};

/// Selected remote endpoint plus the Files controller's existing intent fence.
/// The GTK-only fence never crosses into the reader thread.
#[derive(Clone)]
pub(crate) struct RemoteSource {
    pub host: crate::config::RemoteHost,
    pub is_current: Rc<dyn Fn() -> bool>,
}

static READER_BUSY: AtomicBool = AtomicBool::new(false);
const PAGE: &str = "local-source-preview";
#[derive(Default)]
pub(crate) struct PreviewState {
    current: RefCell<Option<Rc<PreviewPanel>>>,
    previous: RefCell<String>,
    restore: RefCell<Option<Box<dyn Fn()>>>,
}

fn candidate(raw: &str, explicit_literal: bool) -> Option<PathBuf> {
    if raw.len() > local_reference::MAX_REFERENCE_BYTES {
        return None;
    }
    let path = if raw.starts_with("file:///") || raw.starts_with("file://localhost/") {
        gtk4::gio::File::for_uri(raw).path()?.to_str()?.to_owned()
    } else {
        raw.to_owned()
    };
    let parsed = local_reference::parse_candidate(&path)?;
    let path = PathBuf::from(&parsed.exact_path);
    let plausible = explicit_literal
        || path.is_absolute()
        || parsed.exact_path.contains('/')
        || super::local_preview_tokens::is_bare_source_name(&parsed.exact_path);
    (plausible
        && !parsed.exact_path.contains('$')
        && !path.starts_with("~")
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir)))
    .then_some(path)
}

thread_local! {
    // Weak registrations never keep a closed pane or its PTY alive.
    static OWNERS: RefCell<Vec<std::rc::Weak<crate::block_view::TermView>>> = const { RefCell::new(Vec::new()) };
    static PANELS: RefCell<Vec<std::rc::Weak<PreviewPanel>>> = const { RefCell::new(Vec::new()) };
}

/// Window shortcuts run before the preview's capture controller. Give only
/// this window's focused input method first refusal while composing.
pub(crate) fn composing(window: &impl IsA<gtk4::Window>) -> bool {
    PANELS.with(|panels| {
        panels
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .any(|panel| {
                panel.active.get()
                    && panel.composing()
                    && panel.root.root().as_ref() == Some(window.as_ref().upcast_ref())
            })
    })
}

fn track_input(entry: &gtk4::Entry) -> FindInput {
    let input = FindInput::default();
    input.bind(entry);
    input
}

pub(crate) fn register_owner(view: &Rc<crate::block_view::TermView>) {
    OWNERS.with(|owners| {
        let mut owners = owners.borrow_mut();
        owners.retain(|owner| owner.strong_count() > 0);
        owners.push(Rc::downgrade(view));
    });
}
#[cfg(anvil_legacy_renderer)]
fn host_owns_click(terminal: &vte4::Terminal) -> bool {
    if !terminal.is_input_enabled() {
        return true;
    }
    OWNERS.with(|owners| {
        owners
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .any(|view| {
                view.legacy_terminal() == Some(terminal) && view.host_owns_local_preview_click()
            })
    })
}
type ConversationPreview = Rc<dyn Fn(&gtk4::Widget, &str)>;
type WindowPreview = (
    gtk4::glib::WeakRef<gtk4::Widget>,
    Rc<dyn Fn(&gtk4::Widget, ReadTarget)>,
);
thread_local! {
    static CONVERSATION_PREVIEWS: RefCell<Vec<WindowPreview>> = const { RefCell::new(Vec::new()) };
}

/// Embed the same confirmation-first reader inside a native conversation stack.
pub(crate) fn native_conversation_preview(stack: &gtk4::Stack) -> ConversationPreview {
    let state = Rc::new(PreviewState::default());
    state.observe_stack(stack);
    let stack = stack.downgrade();
    Rc::new(move |origin, raw| {
        let (Some(stack), Some(path)) = (stack.upgrade(), candidate(raw, true)) else {
            return;
        };
        let ui = Rc::new(PreviewUi {
            side_stack: stack,
            show: Box::new(|| {}),
            capture: Box::new(|| Box::new(|| {})),
        });
        show_candidate(&ui, &state, origin, ReadTarget::terminal(path, None));
    })
}

/// Reuse the terminal-reference confirmation path; never read from the activity renderer.
pub(crate) fn preview_conversation_reference(origin: &gtk4::Widget, raw: &str) {
    if let Some(path) = candidate(raw, true) {
        let _ = present_local(origin, ReadTarget::terminal(path, None));
    }
}

pub(crate) fn preview_codex_file(origin: &gtk4::Widget, path: PathBuf) -> Result<(), &'static str> {
    present_local(
        origin,
        ReadTarget {
            path,
            mode: ReadMode::Codex,
        },
    )
}

fn present_local(origin: &gtk4::Widget, target: ReadTarget) -> Result<(), &'static str> {
    let callback = CONVERSATION_PREVIEWS
        .with(|owners| {
            owners.borrow().iter().find_map(|(window, callback)| {
                (window.upgrade()?.root() == origin.root()).then(|| callback.clone())
            })
        })
        .ok_or("Preview sidebar unavailable")?;
    callback(origin, target);
    Ok(())
}

struct PreviewUi {
    side_stack: gtk4::Stack,
    show: Box<dyn Fn()>,
    capture: Box<dyn Fn() -> Box<dyn Fn()>>,
}

type PreviewHit = (gtk4::Widget, ReadTarget);

#[cfg(anvil_shared_terminal)]
fn shared_text_at(document: &gtk4::TextView, x: f64, y: f64) -> Option<(String, usize)> {
    if let Some(text) = jterm_gtk_view::finished_text_at(document, x, y) {
        return Some(text);
    }
    let embedded = OWNERS.with(|owners| {
        owners
            .borrow()
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .find_map(|view| view.local_reference_text_at(document, x, y))
    });
    if embedded.is_some() {
        return embedded;
    }
    #[cfg(target_os = "linux")]
    {
        let ancestors =
            std::iter::successors(Some(document.clone().upcast()), gtk4::Widget::parent);
        ancestors.into_iter().find_map(|widget| {
            crate::shared_terminal::SharedTerminal::local_reference_text_at(&widget, document, x, y)
        })
    }
    #[cfg(not(target_os = "linux"))]
    None
}

fn hit(window: &gtk4::Widget, x: f64, y: f64) -> Option<PreviewHit> {
    let mut picked = window.pick(x, y, gtk4::PickFlags::DEFAULT)?;
    loop {
        #[cfg(anvil_shared_terminal)]
        if let Some(document) = picked.downcast_ref::<gtk4::TextView>() {
            let point =
                window.compute_point(document, &gtk4::graphene::Point::new(x as f32, y as f32))?;
            let (text, byte) = shared_text_at(document, point.x().into(), point.y().into())?;
            let reference = jterm_core::link::document_local_source_at(&text, byte)?;
            return candidate(&reference.target, reference.delimited)
                .map(|path| (picked, ReadTarget::terminal(path, reference.location)));
        }
        #[cfg(anvil_legacy_renderer)]
        if let Some(terminal) = picked.downcast_ref::<vte4::Terminal>() {
            return native_hit(window, terminal, x, y);
        }
        picked = picked.parent()?;
    }
}

#[cfg(anvil_legacy_renderer)]
fn native_hit(
    window: &gtk4::Widget,
    terminal: &vte4::Terminal,
    x: f64,
    y: f64,
) -> Option<PreviewHit> {
    if !host_owns_click(terminal) {
        return None;
    }
    let point = window.compute_point(terminal, &gtk4::graphene::Point::new(x as f32, y as f32))?;
    // Explicit hyperlinks and the existing URL matcher take priority; never
    // reinterpret a refused remote OSC8 label as a local path.
    let explicit = terminal.check_hyperlink_at(point.x().into(), point.y().into());
    let reference = if explicit.is_none() {
        crate::vte_reference::hit(terminal, point.x().into(), point.y().into())
    } else {
        None
    };
    if reference
        .as_ref()
        .is_some_and(|reference| reference.blocked)
    {
        return None;
    }
    let explicit_literal = reference.as_ref().is_some_and(|reference| !reference.web);
    let location = reference.as_ref().and_then(|reference| reference.location);
    let raw = explicit
        .map(|s| s.to_string())
        .or_else(|| reference.map(|reference| reference.target))
        .or_else(|| {
            terminal
                .check_match_at(point.x().into(), point.y().into())
                .0
                .map(|s| s.to_string())
        });
    let owner = terminal.clone().upcast();
    if let Some(raw) = raw {
        return candidate(&raw, explicit_literal)
            .map(|path| (owner, ReadTarget::terminal(path, location)));
    }
    // Click-local probing does not register a competing URL/selection matcher.
    thread_local! {
        static LOCAL_REFERENCE: Option<vte4::Regex> = vte4::Regex::for_match(
            super::local_preview_tokens::PATTERN, pcre2_sys::PCRE2_MULTILINE).ok();
    }
    LOCAL_REFERENCE.with(|regex| {
        terminal
            .check_regex_simple_at(point.x().into(), point.y().into(), &[regex.as_ref()?], 0)
            .first()
            .and_then(|raw| candidate(raw, false))
            .map(|path| (owner, ReadTarget::terminal(path, None)))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadMode {
    Exact,
    // Already verified by the focused Codex path transaction or artifact gesture.
    Codex,
    LiteralFirst,
    AtLocation(SourceLocation),
}

impl ReadMode {
    fn location(self) -> Option<SourceLocation> {
        match self {
            Self::AtLocation(location) => Some(location),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ReadTarget {
    path: PathBuf,
    mode: ReadMode,
}

impl ReadTarget {
    fn exact(path: PathBuf) -> Self {
        Self {
            path,
            mode: ReadMode::Exact,
        }
    }

    fn terminal(path: PathBuf, location: Option<SourceLocation>) -> Self {
        Self {
            path,
            mode: location.map_or(ReadMode::LiteralFirst, ReadMode::AtLocation),
        }
    }

    fn is_terminal_reference(&self) -> bool {
        !matches!(self.mode, ReadMode::Exact | ReadMode::Codex)
    }

    // Freeze the choice on the original reference. A reload of e.g.
    // report.json:23 must not switch to reformatted JSON after resolving it.
    fn use_document_reader(&self) -> bool {
        self.mode == ReadMode::Codex
            || (self.mode.location().is_none()
                && crate::codex_document::prefers_document(&self.path)
                && !builtin_raster(&self.path))
    }

    fn confirmation_target(&self) -> String {
        let Some(location) = self.mode.location() else {
            return reader::confirmation_target(&self.path);
        };
        let coordinates = match location.column {
            Some(column) => format!("line {}, column {column} (reported)", location.line),
            None => format!("line {}", location.line),
        };
        format!(
            "Local source location\n{} ({coordinates})",
            self.path.display()
        )
    }
}

fn builtin_raster(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["png", "jpg", "jpeg"]
            .iter()
            .any(|ext| e.eq_ignore_ascii_case(ext))
    })
}

// The worker returns the page it actually read. A shortened document can
// return its first page even when we requested a later one.
struct PreviewSnapshot {
    preview: LoadedPreview,
    label: String,
    page: usize,
    pages: usize,
}

impl PreviewSnapshot {
    fn single(preview: LoadedPreview) -> Self {
        Self {
            preview,
            label: String::new(),
            page: 0,
            pages: 1,
        }
    }
}

fn load_document(path: PathBuf, page: usize) -> std::io::Result<PreviewSnapshot> {
    use crate::codex_document::{load_current, Content};
    let (page, document) = match load_current(&path, page) {
        Ok(doc) => doc,
        Err(error) if page == 0 && builtin_raster(&path) => {
            let content = read_exact(&path).map_err(|_| std::io::Error::other(error))?;
            return Ok(PreviewSnapshot::single(LoadedPreview {
                path,
                content,
                location: None,
            }));
        }
        Err(error) => return Err(std::io::Error::other(error)),
    };
    let content = match document.content {
        Content::Image {
            width,
            height,
            rgba,
        } => PreviewContent::Image(super::local_preview_image::RgbaPreview {
            width,
            height,
            pixels: rgba,
        }),
        Content::Text(text) => {
            PreviewContent::Text(local_preview_file::source_text(text.into_bytes())?)
        }
    };
    Ok(PreviewSnapshot {
        preview: LoadedPreview {
            path,
            content,
            location: None,
        },
        label: document.label,
        page,
        pages: document.pages,
    })
}

struct PreviewPanel {
    open_default: gtk4::Button,
    page: Cell<usize>,
    // Only the latest destination is retained while one decoder is running.
    // The rendered page stays committed until we have a usable result.
    requested_page: Cell<Option<usize>>,
    page_label: gtk4::Label,
    page_count: Cell<usize>,
    submit_on_load: Cell<bool>,
    page_number: gtk4::Entry,
    open_serial: Cell<u64>,
    open_error: gtk4::Label,
    previous_page: gtk4::Button,
    next_page: gtk4::Button,
    codex: bool,
    document: bool,
    page_controls: gtk4::Box,
    converted: Cell<bool>,
    remote: Option<RemoteSource>,
    root: gtk4::Box,
    focus_origin: gtk4::glib::WeakRef<gtk4::Widget>,
    filename: gtk4::Label,
    path: gtk4::Label,
    meta: gtk4::Box,
    approval: gtk4::ScrolledWindow,
    disclosure: gtk4::Label,
    directory_input: FindInput,
    directory: gtk4::Entry,
    prepare: gtk4::Button,
    confirm: gtk4::Button,
    status: gtk4::Label,
    read_status: gtk4::Label,
    tools: gtk4::FlowBox,
    reload: gtk4::Button,
    wrap_toggle: gtk4::ToggleButton,
    markdown_toggle: gtk4::ToggleButton,
    outline_toggle: gtk4::ToggleButton,
    close: gtk4::Button,
    copy_path: gtk4::Button,
    copy_text: gtk4::Button,
    copy_line: gtk4::Button,
    copy_location: gtk4::Button,
    line_feedback: Cell<Option<gtk4::glib::SourceId>>,
    outline_scroll: gtk4::ScrolledWindow,
    outline_box: gtk4::Box,
    source_tools: gtk4::Box,
    line_input: FindInput,
    line: gtk4::Entry,
    find: gtk4::ToggleButton,
    find_tools: gtk4::Box,
    find_input: FindInput,
    find_query: gtk4::Entry,
    match_case: gtk4::CheckButton,
    whole_word: gtk4::CheckButton,
    find_count: gtk4::Label,
    find_previous: gtk4::Button,
    find_next: gtk4::Button,
    matches: RefCell<SourceMatches>,
    cached_source: RefCell<local_preview_file::SourceText>,
    cached_outline: RefCell<Vec<OutlineItem>>,
    zoom_bar: gtk4::FlowBox,
    zoom: gtk4::DropDown,
    checker_toggle: gtk4::ToggleButton,
    texture: RefCell<Option<gtk4::gdk::Texture>>,
    body: gtk4::Stack,
    gutter: gtk4::TextView,
    text: gtk4::TextView,
    markdown_box: gtk4::Box,
    highlight: gtk4::TextTag,
    column_tag: gtk4::TextTag,
    syntax_tags: [gtk4::TextTag; 7],
    match_tag: gtk4::TextTag,
    active_match_tag: gtk4::TextTag,
    picture: gtk4::Picture,
    image_scroll: gtk4::ScrolledWindow,
    target: RefCell<Option<ReadTarget>>,
    read_approved: Cell<bool>,
    active: Cell<bool>,
    loaded: Cell<bool>,
    loading: Cell<bool>,
    is_markdown: Cell<bool>,
    seek: Cell<Option<(usize, LineTarget)>>,
    pending_scroll: RefCell<Option<gtk4::TickCallbackId>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineTarget {
    LineOnly,
    ThroughLine(usize),
    // Resolve from the current match at copy time. A reload may change the
    // source column even when the visible text and byte range are identical.
    FindMatch,
    // External tools may use bytes, UTF-16 units or screen positions.
    Reported(usize),
    Source(usize),
}

impl LineTarget {
    fn last_line(self, first: usize) -> usize {
        match self {
            Self::ThroughLine(last) => last,
            _ => first,
        }
    }
}

const MAX_JUMP_BYTES: usize = 32;
const MAX_FIND_CHARS: i32 = 256;
const FIND_LIMIT_HINT: &str = "Use up to 256 characters on a single line.";

fn invalid_find_query(query: &str) -> bool {
    query.contains(['\r', '\n']) || query.chars().count() > MAX_FIND_CHARS as usize
}

fn parse_jump(input: &str) -> Option<(usize, LineTarget)> {
    fn number(value: &str) -> Option<usize> {
        let value = value.trim_matches(' ');
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse().ok().filter(|&n| n > 0)
    }
    if input.len() > MAX_JUMP_BYTES {
        return None;
    }
    if let Some((first, last)) = input.split_once('-') {
        let (first, last) = (number(first)?, number(last)?);
        return (first <= last).then_some((first, LineTarget::ThroughLine(last)));
    }
    match input.split_once([':', '：']) {
        Some((line, column)) => Some((number(line)?, LineTarget::Source(number(column)?))),
        None => Some((number(input)?, LineTarget::LineOnly)),
    }
}

enum ScrollTarget {
    Offset(f64),
    DisplayByte(usize),
}

fn match_tag(active: bool) -> gtk4::TextTag {
    let [red, green, blue] = match_background(active).map(|channel| f32::from(channel) / 255.0);
    gtk4::TextTag::builder()
        .background_rgba(&gtk4::gdk::RGBA::new(red, green, blue, 1.0))
        .foreground_rgba(&gtk4::gdk::RGBA::new(0.14, 0.09, 0.03, 1.0))
        .build()
}

fn syntax_tag(kind: TokenKind) -> gtk4::TextTag {
    let [r, g, b] = kind.rgb().map(|c| f32::from(c) / 255.0);
    gtk4::TextTag::builder()
        .foreground_rgba(&gtk4::gdk::RGBA::new(r, g, b, 1.0))
        .build()
}

// GtkViewport allocates the picture after a zoom, scale change or reload.
// Keep the center as a fraction of the image, including at high DPI.
fn keep_image_center(scroll: &gtk4::Adjustment) {
    let bounds = |axis: &gtk4::Adjustment| (axis.upper(), axis.page_size());
    let capture = move |axis: &gtk4::Adjustment| {
        let (size, page) = bounds(axis);
        let fraction = if size > page {
            (axis.value() + page / 2.0) / size
        } else {
            0.5
        };
        ((size, page), fraction)
    };
    let anchor = Rc::new(Cell::new(capture(scroll)));
    scroll.connect_value_changed({
        let anchor = anchor.clone();
        move |axis| {
            // GTK can clamp the old offset before emitting "changed" on
            // shrink. Only a pan within the same bounds moves our anchor.
            if bounds(axis) == anchor.get().0 {
                anchor.set(capture(axis));
            }
        }
    });
    scroll.connect_changed(move |axis| {
        let (_, center) = anchor.get();
        axis.set_value(center * axis.upper() - axis.page_size() / 2.0);
        anchor.set(capture(axis));
    });
}

fn flash_copied(button: &gtk4::Button, original: &'static str) {
    flash_copied_then(button, move |button| button.set_label(original));
}

fn flash_copied_then(
    button: &gtk4::Button,
    restore: impl FnOnce(&gtk4::Button) + 'static,
) -> gtk4::glib::SourceId {
    button.set_label("Copied ✓");
    button.add_css_class("local-preview-copied");
    let weak = button.downgrade();
    gtk4::glib::timeout_add_local_once(Duration::from_millis(1200), move || {
        if let Some(button) = weak.upgrade() {
            restore(&button);
            button.remove_css_class("local-preview-copied");
        }
    })
}

fn build_meta_chip(text: &str, accent: bool) -> gtk4::Label {
    let chip = gtk4::Label::new(Some(text));
    // Keep row and column coordinates visible in a narrow inspector. The
    // full single-line label still serves as the tooltip.
    if let Some((rows, columns)) = text.split_once(" · cols ") {
        chip.set_text(&format!("{rows}\ncols {columns}"));
        chip.set_xalign(0.0);
    }
    chip.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    chip.set_tooltip_text(Some(text));
    chip.add_css_class("local-preview-chip");
    if accent {
        chip.add_css_class("local-preview-chip-accent");
    }
    chip
}

fn wrapped_label(text: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .max_width_chars(36)
        .build()
}

fn md_wrapped_label(text: &str) -> gtk4::Label {
    let mut plain = String::with_capacity(text.len());
    let attrs = gtk4::pango::AttrList::new();
    for inline in parse_markdown_inlines(text) {
        let start = plain.len() as u32;
        match inline {
            MdInline::Plain(s) => plain.push_str(&s),
            MdInline::Bold(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut attr = gtk4::pango::AttrInt::new_weight(gtk4::pango::Weight::Bold);
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            }
            MdInline::Italic(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut attr = gtk4::pango::AttrInt::new_style(gtk4::pango::Style::Italic);
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            }
            MdInline::Code(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut fam = gtk4::pango::AttrString::new_family("DejaVu Sans Mono");
                fam.set_start_index(start);
                fam.set_end_index(end);
                attrs.insert(fam);
                let mut fg = gtk4::pango::AttrColor::new_foreground(32000, 53000, 65535);
                fg.set_start_index(start);
                fg.set_end_index(end);
                attrs.insert(fg);
                let mut bg = gtk4::pango::AttrColor::new_background(5600, 9000, 14500);
                bg.set_start_index(start);
                bg.set_end_index(end);
                attrs.insert(bg);
            }
            MdInline::Strike(s) => {
                plain.push_str(&s);
                let end = plain.len() as u32;
                let mut attr = gtk4::pango::AttrInt::new_strikethrough(true);
                attr.set_start_index(start);
                attr.set_end_index(end);
                attrs.insert(attr);
            }
        }
    }
    let lbl = gtk4::Label::builder()
        .label(&plain)
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .selectable(true)
        .build();
    lbl.set_attributes(Some(&attrs));
    lbl
}

fn highlighted_code_label(code: &str, lang_tag: &str) -> gtk4::Label {
    let lbl = gtk4::Label::builder()
        .label(code)
        .xalign(0.0)
        .selectable(true)
        .build();
    lbl.add_css_class("local-preview-md-code-text");
    if let Some(lang) = Language::from_fence_tag(lang_tag) {
        if code.len() <= 64_000 {
            let attrs = gtk4::pango::AttrList::new();
            let mut state = LineLexState::default();
            let mut offset = 0usize;
            for line in code.split('\n') {
                for token in tokenize_line_stateful(line, lang, &mut state) {
                    let [r, g, b] = token.kind.rgb();
                    let mut fg = gtk4::pango::AttrColor::new_foreground(
                        u16::from(r) * 257,
                        u16::from(g) * 257,
                        u16::from(b) * 257,
                    );
                    fg.set_start_index((offset + token.range.start) as u32);
                    fg.set_end_index((offset + token.range.end) as u32);
                    attrs.insert(fg);
                }
                offset += line.len() + 1;
            }
            lbl.set_attributes(Some(&attrs));
        }
    }
    lbl
}

fn scroll_body() -> gtk4::ScrolledWindow {
    gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .min_content_width(1)
        .min_content_height(1)
        .build()
}

impl PreviewPanel {
    fn composing(&self) -> bool {
        self.find_input.composing()
            || self.line_input.composing()
            || self.directory_input.composing()
    }

    fn owns_focus(&self) -> bool {
        self.root
            .root()
            .and_then(|root| gtk4::prelude::RootExt::focus(&root))
            .is_some_and(|widget| widget.is_ancestor(&self.root))
    }

    fn focus_on_first_map(self: &Rc<Self>, relative: bool) {
        let weak = Rc::downgrade(self);
        let first = Cell::new(true);
        self.root.connect_map(move |_| {
            if !first.replace(false) {
                return;
            }
            let weak = weak.clone();
            gtk4::glib::idle_add_local_once(move || {
                if let Some(panel) = weak
                    .upgrade()
                    .filter(|panel| panel.active.get() && panel.root.is_mapped())
                {
                    if relative {
                        panel.directory.grab_focus();
                    } else {
                        panel.confirm.grab_focus();
                    }
                }
            });
        });
    }

    fn new(
        target: ReadTarget,
        remote: Option<RemoteSource>,
        close_preview: impl Fn(&Rc<Self>) + 'static,
    ) -> Rc<Self> {
        let from_terminal = target.is_terminal_reference();
        let path = &target.path;
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        root.add_css_class("local-preview");
        root.set_margin_top(8);
        root.set_margin_bottom(8);
        root.set_margin_start(8);
        root.set_margin_end(8);

        let filename = gtk4::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .build();
        filename.add_css_class("local-preview-filename");
        let source_pill = gtk4::Label::new(Some(
            remote
                .as_ref()
                .map(|source| format!("Remote · {}", source.host.name))
                .as_deref()
                .unwrap_or("Local"),
        ));
        source_pill.add_css_class("local-preview-source-pill");
        source_pill.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        source_pill.set_max_width_chars(16);
        let close = gtk4::Button::with_label("×");
        close.set_tooltip_text(Some("Close preview (Esc)"));
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        header.add_css_class("local-preview-header");
        header.append(&filename);
        header.append(&source_pill);
        header.append(&close);
        let path_label = gtk4::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::Middle)
            .selectable(true)
            .build();
        path_label.add_css_class("local-preview-path");
        let meta = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        meta.add_css_class("local-preview-meta");
        meta.set_visible(false);

        let relative = !path.is_absolute();
        let approval = scroll_body();
        approval.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let prompt = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        prompt.add_css_class("local-preview-approval");
        prompt.append(&wrapped_label(
            "Confirm that the terminal reference belongs to this computer before reading.",
        ));
        let directory = gtk4::Entry::builder()
            .placeholder_text("Absolute local directory")
            .tooltip_text("Type the directory on this computer.")
            .max_length(4096)
            .width_chars(1)
            .visible(relative)
            .build();
        let prepare = gtk4::Button::with_label("Prepare local target");
        prepare.set_visible(relative);
        prepare.set_sensitive(false);
        let disclosure = wrapped_label("");
        disclosure.set_selectable(true);
        let confirm = gtk4::Button::with_label("Read local file");
        confirm.set_sensitive(!relative);
        prompt.append(&directory);
        prompt.append(&prepare);
        prompt.append(&disclosure);
        prompt.append(&confirm);
        approval.set_child(Some(&prompt));
        approval.set_visible(from_terminal);

        let tools = gtk4::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(5)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        let reload = gtk4::Button::with_label("Reload");
        reload.set_tooltip_text(Some("Reload file (Ctrl+R)"));
        // A terminal reference still needs explicit confirmation, even if
        // its absolute target is already known.
        reload.set_sensitive(!from_terminal);
        let wrap_toggle = gtk4::ToggleButton::with_label("Wrap");
        wrap_toggle.set_tooltip_text(Some("Toggle soft line wrapping"));
        wrap_toggle.set_visible(false);
        let markdown_toggle = gtk4::ToggleButton::with_label("Rendered");
        markdown_toggle.set_tooltip_text(Some("Toggle inert rendered Markdown view"));
        markdown_toggle.set_visible(false);
        let outline_toggle = gtk4::ToggleButton::with_label("Outline");
        outline_toggle.set_tooltip_text(Some("Toggle document outline / symbols"));
        outline_toggle.set_visible(false);
        let copy_path = crate::immediate_button::with_label("Copy path");
        let copy_text = crate::immediate_button::with_label("Copy text");
        copy_text.set_visible(false);
        let copy_line = crate::immediate_button::with_label("Copy line");
        copy_line.update_property(&[gtk4::accessible::Property::KeyShortcuts("Alt+L")]);
        copy_line.set_visible(false);
        copy_line.set_sensitive(false);
        let copy_location = crate::immediate_button::with_label("Copy location");
        copy_location.update_property(&[gtk4::accessible::Property::KeyShortcuts("Alt+C")]);
        copy_location.set_visible(false);
        copy_location.set_sensitive(false);
        copy_path.set_sensitive(false);
        let open_default = gtk4::Button::with_label("Open in default app");
        open_default.set_tooltip_text(Some("Open the original local file (Ctrl+O)"));
        open_default.set_visible(remote.is_none());
        open_default.set_sensitive(false);
        let previous_page = gtk4::Button::from_icon_name("go-previous-symbolic");
        previous_page.set_tooltip_text(Some("Previous page (Alt+PageUp) · First (Alt+Home)"));
        let next_page = gtk4::Button::from_icon_name("go-next-symbolic");
        next_page.set_tooltip_text(Some("Next page (Alt+PageDown) · Last (Alt+End)"));
        let page_number = gtk4::Entry::builder()
            .width_chars(3)
            .max_width_chars(5)
            .max_length(5)
            .input_purpose(gtk4::InputPurpose::Digits)
            .tooltip_text("Jump to page (Ctrl+J, then Enter) · First / last (Alt+Home / Alt+End)")
            .build();
        let page_label = gtk4::Label::new(None);
        let pages = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        pages.set_visible(false);
        pages.append(&previous_page);
        pages.append(&page_number);
        pages.append(&page_label);
        pages.append(&next_page);
        tools.append(&open_default);
        tools.append(&pages);
        tools.append(&reload);
        tools.append(&wrap_toggle);
        tools.append(&markdown_toggle);
        tools.append(&outline_toggle);
        tools.append(&copy_path);
        tools.append(&copy_text);
        tools.append(&copy_line);
        tools.append(&copy_location);
        tools.set_visible(!from_terminal);

        let outline_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let outline_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .max_content_height(156)
            .propagate_natural_height(true)
            .child(&outline_box)
            .visible(false)
            .build();
        outline_scroll.add_css_class("local-preview-outline");

        let source_tools = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let line = gtk4::Entry::builder()
            .placeholder_text("Line:column")
            .tooltip_text("Go to a line, line:column or range like 12-16 (Ctrl+G). Count Unicode characters from 1.")
            .truncate_multiline(false)
            // One extra character makes a truncated paste fail validation.
            .max_length((MAX_JUMP_BYTES + 1) as i32)
            .width_chars(4)
            .hexpand(true)
            .build();
        let jump = gtk4::Button::with_label("Go");
        jump.set_tooltip_text(Some("Jump to a line, line:column or line range"));
        source_tools.append(&line);
        source_tools.append(&jump);
        let find = gtk4::ToggleButton::with_label("Find");
        find.set_tooltip_text(Some("Find in file (Ctrl+F uses selected source text)"));
        source_tools.append(&find);
        source_tools.set_visible(false);

        let find_query = gtk4::Entry::builder()
            .placeholder_text("Find in file…")
            .tooltip_text("Search literal text. Enter / Shift+Enter for next / previous, Ctrl+Home / End for first / last indexed match, Esc to close.")
            .width_chars(1)
            .truncate_multiline(false)
            // Keep one extra character to reject an overlong pasted prefix.
            .max_length(MAX_FIND_CHARS + 1)
            .hexpand(true)
            .build();
        find_query.update_property(&[gtk4::accessible::Property::KeyShortcuts(
            "F3 Shift+F3 Control+Home Control+End",
        )]);
        let find_previous = gtk4::Button::with_label("Prev");
        find_previous.set_tooltip_text(Some("Previous match (Shift+F3)"));
        let find_next = gtk4::Button::with_label("Next");
        find_next.set_tooltip_text(Some("Next match (F3)"));
        let match_case = gtk4::CheckButton::with_label("Aa");
        match_case.set_tooltip_text(Some("Match case (Alt+A in Find)"));
        match_case.update_property(&[
            gtk4::accessible::Property::Label("Match case"),
            gtk4::accessible::Property::KeyShortcuts("Alt+A"),
        ]);
        match_case.set_active(true);
        let whole_word = gtk4::CheckButton::with_label("W");
        whole_word.set_tooltip_text(Some("Match whole word (Alt+W in Find)"));
        whole_word.update_property(&[
            gtk4::accessible::Property::Label("Match whole word"),
            gtk4::accessible::Property::KeyShortcuts("Alt+W"),
        ]);
        let search_row = gtk4::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(5)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        search_row.append(&find_previous);
        search_row.append(&find_next);
        search_row.append(&match_case);
        search_row.append(&whole_word);
        let find_count = wrapped_label("");
        find_count.add_css_class("dim-label");
        let find_tools = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        find_tools.append(&find_query);
        find_tools.append(&search_row);
        find_tools.append(&find_count);
        find_tools.set_visible(false);

        let zoom_bar = gtk4::FlowBox::builder()
            .min_children_per_line(1)
            .max_children_per_line(4)
            .column_spacing(4)
            .row_spacing(4)
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        let zoom_out = gtk4::Button::with_label("−");
        zoom_out.set_tooltip_text(Some("Zoom out"));
        let zoom_labels = ImageZoom::OPTIONS.map(|zoom| zoom.to_string());
        let zoom = gtk4::DropDown::from_strings(&zoom_labels.each_ref().map(String::as_str));
        zoom.set_tooltip_text(Some("Image zoom"));
        zoom.set_hexpand(true);
        let zoom_in = gtk4::Button::with_label("+");
        zoom_in.set_tooltip_text(Some("Zoom in"));
        let checker_toggle = gtk4::ToggleButton::with_label("Grid");
        checker_toggle.set_tooltip_text(Some("Toggle transparency checkerboard"));
        checker_toggle.set_active(true);
        zoom_bar.append(&zoom_out);
        zoom_bar.append(&zoom);
        zoom_bar.append(&zoom_in);
        zoom_bar.append(&checker_toggle);
        zoom_bar.set_visible(false);

        let status = wrapped_label("");
        status.add_css_class("local-preview-status");
        status.set_visible(false);
        let read_status = wrapped_label("");
        read_status.add_css_class("local-preview-banner");
        read_status.set_visible(false);

        let gutter = gtk4::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .can_focus(false)
            .monospace(true)
            .justification(gtk4::Justification::Right)
            .wrap_mode(gtk4::WrapMode::None)
            .left_margin(6)
            .right_margin(6)
            .top_margin(6)
            .bottom_margin(6)
            .build();
        gutter.add_css_class("local-preview-gutter");
        let gutter_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::External)
            .vexpand(true)
            .child(&gutter)
            .build();

        let text = gtk4::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .monospace(true)
            .wrap_mode(gtk4::WrapMode::None)
            .left_margin(8)
            .right_margin(8)
            .top_margin(6)
            .bottom_margin(6)
            .build();
        text.add_css_class("local-preview-textview");
        let highlight = gtk4::TextTag::builder()
            .paragraph_background_rgba(&gtk4::gdk::RGBA::new(0.24, 0.36, 0.62, 0.34))
            .build();
        let column_tag = gtk4::TextTag::builder()
            .background_rgba(&gtk4::gdk::RGBA::new(0.55, 0.81, 1.0, 1.0))
            .foreground_rgba(&gtk4::gdk::RGBA::new(0.05, 0.10, 0.20, 1.0))
            .underline(gtk4::pango::Underline::Single)
            .build();
        let syntax_tags = TokenKind::ALL.map(syntax_tag);
        let table = text.buffer().tag_table();
        let active_match_tag = match_tag(true);
        let match_tag = match_tag(false);
        // Highlight the exact jump target even when it falls inside a match.
        table.add(&highlight);
        for tag in &syntax_tags {
            table.add(tag);
        }
        table.add(&match_tag);
        table.add(&active_match_tag);
        table.add(&column_tag);

        let source_scroll = scroll_body();
        source_scroll.set_child(Some(&text));
        // Keep line-number gutter synchronized with source_scroll's vertical adjustment.
        let gutter_vadj = gutter_scroll.vadjustment();
        source_scroll
            .vadjustment()
            .connect_value_changed(move |adj| {
                gutter_vadj.set_value(adj.value());
            });
        let source_frame = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        source_frame.add_css_class("local-preview-code-frame");
        source_frame.set_vexpand(true);
        source_frame.append(&gutter_scroll);
        source_frame.append(&source_scroll);

        let markdown_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        markdown_box.add_css_class("local-preview-markdown");
        let markdown_scroll = scroll_body();
        markdown_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        markdown_scroll.set_child(Some(&markdown_box));

        let picture = gtk4::Picture::builder()
            .can_shrink(true)
            .content_fit(gtk4::ContentFit::ScaleDown)
            .build();
        let image_scroll = scroll_body();
        image_scroll.add_css_class("local-preview-image-scroll");
        image_scroll.add_css_class("local-preview-checkerboard");
        image_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Never);
        image_scroll.set_child(Some(&picture));
        let body = gtk4::Stack::builder().vexpand(true).visible(false).build();
        body.add_named(&source_frame, Some("source"));
        body.add_named(&markdown_scroll, Some("markdown"));
        body.add_named(&image_scroll, Some("image"));

        root.append(&header);
        root.append(&path_label);
        root.append(&meta);
        root.append(&status);
        let open_error = wrapped_label("");
        open_error.add_css_class("local-preview-banner");
        open_error.add_css_class("local-preview-banner-error");
        open_error.set_visible(false);
        root.append(&open_error);
        root.append(&approval);
        root.append(&tools);
        // Keep the page buttons under the pointer when the loading banner appears.
        root.append(&read_status);
        root.append(&outline_scroll);
        root.append(&source_tools);
        root.append(&find_tools);
        root.append(&zoom_bar);
        root.append(&body);

        let panel = Rc::new(Self {
            open_default,
            previous_page,
            next_page,
            page_label,
            page_count: Cell::new(1),
            submit_on_load: Cell::new(false),
            page_number,
            open_serial: Cell::new(0),
            open_error,
            page: Cell::new(0),
            requested_page: Cell::new(None),
            codex: target.mode == ReadMode::Codex,
            document: remote.is_none() && target.use_document_reader(),
            page_controls: pages,
            converted: Cell::new(false),
            remote,
            root,
            focus_origin: gtk4::glib::WeakRef::new(),
            filename,
            path: path_label,
            meta,
            approval,
            disclosure,
            directory_input: track_input(&directory),
            directory,
            prepare,
            confirm,
            status,
            read_status,
            tools,
            reload,
            wrap_toggle,
            markdown_toggle,
            outline_toggle,
            close: close.clone(),
            copy_path,
            copy_text,
            copy_line,
            copy_location,
            line_feedback: Cell::new(None),
            outline_scroll,
            outline_box,
            source_tools,
            line_input: track_input(&line),
            line,
            find,
            find_tools,
            find_input: track_input(&find_query),
            find_query,
            match_case,
            whole_word,
            find_count,
            find_previous,
            find_next,
            matches: RefCell::new(SourceMatches::default()),
            cached_source: RefCell::default(),
            cached_outline: RefCell::new(Vec::new()),
            zoom_bar,
            zoom,
            checker_toggle,
            texture: RefCell::new(None),
            body,
            gutter,
            text,
            markdown_box,
            highlight,
            column_tag,
            syntax_tags,
            match_tag,
            active_match_tag,
            picture,
            image_scroll,
            target: RefCell::new((!relative).then(|| target.clone())),
            read_approved: Cell::new(!from_terminal),
            active: Cell::new(true),
            loaded: Cell::new(false),
            loading: Cell::new(false),
            is_markdown: Cell::new(false),
            seek: Cell::new(None),
            pending_scroll: RefCell::new(None),
        });
        PANELS.with(|panels| {
            let mut panels = panels.borrow_mut();
            panels.retain(|panel| panel.strong_count() > 0);
            panels.push(Rc::downgrade(&panel));
        });
        // Focus can move between both entries without unmapping either.
        for (entry, other) in [
            (&panel.line, &panel.find_input),
            (&panel.find_query, &panel.line_input),
        ] {
            let focus = gtk4::EventControllerFocus::new();
            let other = other.clone();
            focus.connect_enter(move |_| other.cancel_preedit());
            entry.add_controller(focus);
        }
        if panel.remote.is_some() {
            let weak = Rc::downgrade(&panel);
            gtk4::glib::timeout_add_local(Duration::from_millis(80), move || {
                let Some(panel) = weak.upgrade().filter(|panel| panel.active.get()) else {
                    return gtk4::glib::ControlFlow::Break;
                };
                if panel
                    .remote
                    .as_ref()
                    .is_some_and(|source| !(source.is_current)())
                {
                    panel.invalidate_remote_source();
                    return gtk4::glib::ControlFlow::Break;
                }
                gtk4::glib::ControlFlow::Continue
            });
        }
        panel.show_path(path);
        if from_terminal && !relative {
            panel.disclosure.set_text(&target.confirmation_target());
        }
        if relative {
            let weak = Rc::downgrade(&panel);
            let reference = target.clone();
            panel.directory.connect_changed(move |entry| {
                if let Some(panel) = weak.upgrade() {
                    let prepared = local_preview_file::selected_local_path(
                        &reference.path,
                        entry.text().as_str(),
                    );
                    panel.prepare.set_sensitive(prepared.is_ok());
                    if let Ok(path) = prepared {
                        let prepared = ReadTarget {
                            path,
                            mode: reference.mode,
                        };
                        panel.disclosure.set_text(&prepared.confirmation_target());
                    } else {
                        panel.disclosure.set_text("");
                    }
                }
            });
            let weak = Rc::downgrade(&panel);
            let reference = target;
            panel.prepare.connect_clicked(move |_| {
                let Some(panel) = weak.upgrade() else {
                    return;
                };
                if panel.target.borrow().is_none() && !panel.directory_input.resume_preedit() {
                    if let Ok(path) = local_preview_file::selected_local_path(
                        &reference.path,
                        panel.directory.text().as_str(),
                    ) {
                        let prepared = ReadTarget {
                            path,
                            mode: reference.mode,
                        };
                        panel.disclosure.set_text(&prepared.confirmation_target());
                        panel.target.replace(Some(prepared));
                        panel.directory.set_editable(false);
                        panel.prepare.set_sensitive(false);
                        panel.confirm.set_sensitive(true);
                    }
                }
            });
        }

        let weak = Rc::downgrade(&panel);
        panel.open_default.connect_clicked(move |_| {
            let Some(panel) = weak.upgrade().filter(|p| {
                p.active.get()
                    && p.read_approved.get()
                    && p.remote.is_none()
                    && p.open_default.is_mapped()
                    && p.open_default.is_sensitive()
            }) else {
                return;
            };
            if let Some(target) = panel.target.borrow().as_ref() {
                panel.launch_default(&target.path);
            };
        });
        let weak = Rc::downgrade(&panel);
        panel.page_number.connect_activate(move |entry| {
            if let Some(panel) = weak.upgrade() {
                if panel.loading.get() && !panel.loaded.get() && panel.editing_page() {
                    // The real bounds are only available after the first read.
                    panel.submit_on_load.set(true);
                    return;
                }
                let number = entry.text().trim().parse::<usize>().ok();
                if let Some(n) = number.filter(|n| (1..=panel.page_count.get()).contains(n)) {
                    if n - 1 != panel.navigation_page() {
                        panel.request_page(n - 1);
                    }
                    if !panel.loading.get() {
                        panel.reset_page_number();
                    }
                } else {
                    entry.add_css_class("error");
                }
                entry.select_region(0, -1);
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.page_number.connect_changed(move |entry| {
            entry.remove_css_class("error");
            if let Some(panel) = weak.upgrade() {
                panel.submit_on_load.set(false);
            }
        });
        let page_focus = gtk4::EventControllerFocus::new();
        let weak = Rc::downgrade(&panel);
        page_focus.connect_enter(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.select_page_number();
            }
        });
        let weak = Rc::downgrade(&panel);
        page_focus.connect_leave(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.submit_on_load.set(false);
                panel.reset_page_number();
            }
        });
        panel.page_number.add_controller(page_focus);
        for (button, direction) in [(&panel.previous_page, -1), (&panel.next_page, 1)] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |button| {
                if let Some(panel) = weak.upgrade().filter(|_| button.is_sensitive()) {
                    if let Some(page) = panel.navigation_page().checked_add_signed(direction) {
                        panel.request_page(page);
                    }
                }
            });
        }
        let close_preview = Rc::new(close_preview);
        let close_click = close_preview.clone();
        let weak = Rc::downgrade(&panel);
        close.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                close_click(&panel);
            }
        });
        let weak = Rc::downgrade(&panel);
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let escape_pressed = Rc::new(Cell::new(false));
        let esc = escape_pressed.clone();
        let weak_press = weak.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            use gtk4::glib::Propagation::{Proceed, Stop};
            let Some(panel) = weak_press.upgrade().filter(|panel| panel.active.get()) else {
                return Proceed;
            };
            if panel.composing() {
                return Proceed;
            }
            let mods = state & gtk4::accelerator_get_default_mod_mask();
            if panel.page_shortcut(key, mods) {
                return Stop;
            }
            let shift_only = mods == ModifierType::SHIFT_MASK;
            let plain_or_shift = mods.is_empty() || shift_only;
            let editing_find = || {
                panel.find_tools.is_visible()
                    && panel
                        .find_query
                        .delegate()
                        .and_downcast::<gtk4::Text>()
                        .is_some_and(|text| text.is_focus())
            };
            match key {
                Key::f | Key::F | Key::g | Key::G
                    if mods == ModifierType::CONTROL_MASK
                        && panel.loaded.get()
                        && !panel.cached_source.borrow().display.is_empty() =>
                {
                    panel.markdown_toggle.set_active(false);
                    let entry = if matches!(key, Key::f | Key::F) {
                        panel.open_find();
                        &panel.find_query
                    } else {
                        &panel.line
                    };
                    entry.grab_focus();
                    entry.select_region(0, -1);
                }
                Key::o | Key::O
                    if mods == ModifierType::CONTROL_MASK
                        && panel.open_default.is_mapped()
                        && panel.open_default.is_sensitive() =>
                {
                    panel.open_default.emit_clicked();
                }
                Key::r | Key::R
                    if mods == ModifierType::CONTROL_MASK
                        && panel.reload.is_mapped()
                        && panel.reload.is_sensitive() =>
                {
                    panel.read()
                }
                Key::c | Key::C
                    if mods == ModifierType::ALT_MASK
                        && panel.copy_location.is_mapped()
                        && panel.copy_location.is_sensitive() =>
                {
                    panel.copy_location.emit_clicked();
                }
                Key::l | Key::L
                    if mods == ModifierType::ALT_MASK
                        && panel.copy_line.is_mapped()
                        && panel.copy_line.is_sensitive() =>
                {
                    panel.copy_line.emit_clicked();
                }
                Key::F3 if plain_or_shift && panel.find_tools.is_visible() => {
                    panel.find_step(shift_only)
                }
                Key::a | Key::A | Key::w | Key::W
                    if mods == ModifierType::ALT_MASK && editing_find() =>
                {
                    let option = if matches!(key, Key::a | Key::A) {
                        &panel.match_case
                    } else {
                        &panel.whole_word
                    };
                    option.set_active(!option.is_active());
                }
                Key::Home | Key::KP_Home | Key::End | Key::KP_End
                    if mods == ModifierType::CONTROL_MASK && editing_find() =>
                {
                    let last = matches!(key, Key::End | Key::KP_End);
                    let hit = panel.matches.borrow_mut().edge(last);
                    if let Some(hit) = hit {
                        panel.reveal_match(hit);
                    }
                }
                Key::Return | Key::KP_Enter | Key::ISO_Enter if shift_only && editing_find() => {
                    panel.find_step(true);
                }
                Key::Escape if mods.is_empty() => {
                    if panel.find.is_active() {
                        panel.find.set_active(false);
                        panel.text.grab_focus();
                    } else {
                        esc.set(true);
                    }
                }
                _ if plain_or_shift && panel.zoom_bar.is_visible() && !panel.editing_page() => {
                    let current = ImageZoom::OPTIONS
                        .get(panel.zoom.selected() as usize)
                        .copied()
                        .unwrap_or_default();
                    let zoom = match key {
                        Key::plus | Key::equal | Key::KP_Add => current.zoom_in(),
                        Key::minus | Key::KP_Subtract => current.zoom_out(),
                        Key::_0 | Key::KP_0 => ImageZoom::Fit,
                        _ => return Proceed,
                    };
                    panel.zoom.set_selected(zoom.index() as u32);
                }
                _ => return Proceed,
            }
            Stop
        });
        keys.connect_key_released(move |_, key, _, _| {
            if key != gtk4::gdk::Key::Escape || !escape_pressed.replace(false) {
                return;
            }
            // The terminal regains focus after the physical key-up, so a
            // held Escape cannot repeat into the terminal after dismissal.
            let weak = weak.clone();
            let close = close_preview.clone();
            gtk4::glib::idle_add_local_once(move || {
                if let Some(panel) = weak.upgrade().filter(|panel| panel.owns_focus()) {
                    close(&panel);
                }
            });
        });
        panel.root.add_controller(keys);
        // Click a source line to highlight it for the line and location actions.
        let text_click = gtk4::GestureClick::new();
        let weak_click = Rc::downgrade(&panel);
        text_click.connect_released(move |_, n_press, x, y| {
            if n_press != 1 {
                return;
            }
            let Some(panel) = weak_click.upgrade() else {
                return;
            };
            if !panel.source_tools.is_visible() || panel.text.buffer().has_selection() {
                return;
            }
            let (_, by) = panel.text.window_to_buffer_coords(
                gtk4::TextWindowType::Widget,
                x as i32,
                y as i32,
            );
            let (iter, _) = panel.text.line_at_y(by);
            let target_line = (iter.line() + 1).max(1) as usize;
            panel.jump_to(target_line, LineTarget::LineOnly, false);
        });
        panel.text.add_controller(text_click);

        // A drag can grow or shrink across line boundaries without changing
        // has-selection. Both copy actions need the final range immediately.
        let weak = Rc::downgrade(&panel);
        panel.text.buffer().connect_mark_set(move |_, _, mark| {
            if matches!(mark.name().as_deref(), Some("insert" | "selection_bound")) {
                if let Some(panel) = weak.upgrade() {
                    panel.update_line_actions();
                }
            }
        });

        let weak = Rc::downgrade(&panel);
        let gutter_scroll_ref = gutter_scroll.clone();
        panel.wrap_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                let wrap = toggle.is_active();
                panel.text.set_wrap_mode(if wrap {
                    gtk4::WrapMode::WordChar
                } else {
                    gtk4::WrapMode::None
                });
                gutter_scroll_ref.set_visible(!wrap);
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.markdown_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                if !panel.is_markdown.get() {
                    return;
                }
                let rendered = toggle.is_active();
                if rendered {
                    panel.rebuild_markdown_view();
                    panel.body.set_visible_child_name("markdown");
                    panel.source_tools.set_visible(false);
                    panel.find_tools.set_visible(false);
                    panel.wrap_toggle.set_visible(false);
                } else {
                    panel.body.set_visible_child_name("source");
                    let has_source = panel.text.buffer().char_count() > 0;
                    panel.source_tools.set_visible(has_source);
                    panel
                        .find_tools
                        .set_visible(has_source && panel.find.is_active());
                    if panel.find_tools.is_visible() {
                        panel.update_match_tags();
                    }
                    panel.wrap_toggle.set_visible(has_source);
                }
                panel.update_line_actions();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.outline_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                panel.outline_scroll.set_visible(toggle.is_active());
                if toggle.is_active() {
                    panel.rebuild_outline_view();
                }
            }
        });
        // Double-click image toggles Fit <-> 100%.
        let image_click = gtk4::GestureClick::new();
        let weak_img_click = Rc::downgrade(&panel);
        image_click.connect_released(move |_, n_press, _, _| {
            if n_press != 2 {
                return;
            }
            if let Some(panel) = weak_img_click.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                panel
                    .zoom
                    .set_selected(current.toggle_fit_actual().index() as u32);
            }
        });
        panel.image_scroll.add_controller(image_click);
        // Ctrl+Scroll zooms image in/out smoothly.
        let image_wheel =
            gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
        let weak_wheel = Rc::downgrade(&panel);
        image_wheel.connect_scroll(move |ctrl, _, dy| {
            if !ctrl
                .current_event_state()
                .contains(gtk4::gdk::ModifierType::CONTROL_MASK)
            {
                return gtk4::glib::Propagation::Proceed;
            }
            if let Some(panel) = weak_wheel.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                let next = if dy < 0.0 {
                    current.zoom_in()
                } else {
                    current.zoom_out()
                };
                panel.zoom.set_selected(next.index() as u32);
                return gtk4::glib::Propagation::Stop;
            }
            gtk4::glib::Propagation::Proceed
        });
        panel.image_scroll.add_controller(image_wheel);
        // Click-drag pans zoomed images.
        let image_drag = gtk4::GestureDrag::new();
        let drag_origin = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
        let drag_origin_begin = drag_origin.clone();
        let weak_drag_begin = Rc::downgrade(&panel);
        image_drag.connect_drag_begin(move |_, _, _| {
            if let Some(panel) = weak_drag_begin.upgrade() {
                drag_origin_begin.set((
                    panel.image_scroll.hadjustment().value(),
                    panel.image_scroll.vadjustment().value(),
                ));
            }
        });
        let weak_drag_update = Rc::downgrade(&panel);
        image_drag.connect_drag_update(move |_, dx, dy| {
            if let Some(panel) = weak_drag_update.upgrade() {
                let (ox, oy) = drag_origin.get();
                let hadj = panel.image_scroll.hadjustment();
                let vadj = panel.image_scroll.vadjustment();
                hadj.set_value(
                    (ox - dx).clamp(hadj.lower(), (hadj.upper() - hadj.page_size()).max(0.0)),
                );
                vadj.set_value(
                    (oy - dy).clamp(vadj.lower(), (vadj.upper() - vadj.page_size()).max(0.0)),
                );
            }
        });
        panel.image_scroll.add_controller(image_drag);

        let weak = Rc::downgrade(&panel);
        zoom_out.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                panel.zoom.set_selected(current.zoom_out().index() as u32);
            }
        });
        let weak = Rc::downgrade(&panel);
        zoom_in.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                let current = ImageZoom::OPTIONS
                    .get(panel.zoom.selected() as usize)
                    .copied()
                    .unwrap_or_default();
                panel.zoom.set_selected(current.zoom_in().index() as u32);
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.checker_toggle.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                if toggle.is_active() {
                    panel
                        .image_scroll
                        .add_css_class("local-preview-checkerboard");
                } else {
                    panel
                        .image_scroll
                        .remove_css_class("local-preview-checkerboard");
                }
            }
        });
        if panel.codex {
            let focus = close.downgrade();
            gtk4::glib::idle_add_local_once(move || {
                if let Some(button) = focus.upgrade().filter(|button| button.is_mapped()) {
                    button.grab_focus();
                }
            });
        } else if from_terminal {
            panel.focus_on_first_map(relative);
        }
        for button in [&panel.confirm, &panel.reload] {
            let weak = Rc::downgrade(&panel);
            let close = close.clone();
            button.connect_clicked(move |button| {
                if !button.is_mapped() || !button.is_sensitive() {
                    return;
                }
                if let Some(panel) = weak.upgrade() {
                    let had_focus = button.has_focus();
                    if button == &panel.confirm {
                        panel.read_approved.set(true);
                    }
                    panel.read();
                    if had_focus && (!button.is_mapped() || !button.is_sensitive()) {
                        close.grab_focus();
                    }
                }
            });
        }
        let weak = Rc::downgrade(&panel);
        jump.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.jump_from_entry();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.line.connect_activate(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.jump_from_entry();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.find.connect_toggled(move |toggle| {
            if let Some(panel) = weak.upgrade() {
                panel.find_tools.set_visible(toggle.is_active());
                panel.update_match_tags();
                if toggle.is_active() {
                    panel.find_query.grab_focus();
                }
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.find_query.connect_changed(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.matches.borrow_mut().clear_active();
                panel.update_matches();
            }
        });
        for option in [&panel.match_case, &panel.whole_word] {
            let weak = Rc::downgrade(&panel);
            option.connect_toggled(move |_| {
                if let Some(panel) = weak.upgrade() {
                    // Keep the active occurrence if it survives the filter.
                    panel.update_matches();
                }
            });
        }
        let weak = Rc::downgrade(&panel);
        panel.find_query.connect_activate(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.find_step(false);
            }
        });
        for (button, previous) in [(&panel.find_next, false), (&panel.find_previous, true)] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.find_step(previous);
                }
            });
        }
        let weak = Rc::downgrade(&panel);
        panel.copy_path.connect_clicked(move |button| {
            if let Some(panel) = weak.upgrade().filter(|panel| panel.loaded.get()) {
                button.clipboard().set_text(panel.path.text().as_str());
                flash_copied(button, "Copy path");
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.copy_text.connect_clicked(move |button| {
            if let Some(panel) = weak
                .upgrade()
                .filter(|panel| panel.loaded.get() && panel.text.buffer().char_count() > 0)
            {
                let buffer = panel.text.buffer();
                button.clipboard().set_text(
                    buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), true)
                        .as_str(),
                );
                flash_copied(button, "Copy text");
            }
        });
        for button in [&panel.copy_line, &panel.copy_location] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |button| {
                let Some(panel) = weak.upgrade() else { return };
                if button == &panel.copy_line {
                    let Some(lines) = panel.selected_source_lines() else {
                        return;
                    };
                    button.clipboard().set_text(&lines);
                } else {
                    let Some(location) = panel.selected_location() else {
                        return;
                    };
                    button.clipboard().set_text(&location);
                }
                // Only the latest copy should claim the clipboard. A change
                // of target cancels this timer and restores both labels.
                panel.update_line_actions();
                let weak = weak.clone();
                panel
                    .line_feedback
                    .set(Some(flash_copied_then(button, move |_| {
                        if let Some(panel) = weak.upgrade() {
                            panel.line_feedback.take();
                            panel.update_line_actions();
                        }
                    })));
            });
        }
        for scroll in panel.image_axes() {
            keep_image_center(&scroll);
        }
        let weak = Rc::downgrade(&panel);
        panel.zoom.connect_selected_notify(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.resize_image();
            }
        });
        let weak = Rc::downgrade(&panel);
        panel.picture.connect_scale_factor_notify(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.resize_image();
            }
        });
        panel
    }

    fn show_path(&self, path: &Path) {
        let value = display_path(path);
        let name = path.file_name().map(|name| display_path(Path::new(name)));
        self.filename.set_text(name.as_deref().unwrap_or(&value));
        self.filename.set_tooltip_text(Some(&value));
        self.path.set_text(&value);
        self.path.set_tooltip_text(Some(&value));
    }

    fn set_meta_chips(&self, chips: &[(&str, bool)]) {
        while let Some(child) = self.meta.first_child() {
            self.meta.remove(&child);
        }
        for (text, accent) in chips {
            self.meta.append(&build_meta_chip(text, *accent));
        }
        self.meta.set_visible(!chips.is_empty());
    }

    fn apply_syntax_highlighting(&self, source: &str, lang: Language) {
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        for tag in &self.syntax_tags {
            buffer.remove_tag(tag, &start, &end);
        }
        if matches!(lang, Language::Plain) || source.len() > 300_000 {
            return;
        }
        let mut state = LineLexState::default();
        for (row, line) in source.split('\n').enumerate() {
            for token in tokenize_line_stateful(line, lang, &mut state) {
                let tag_idx = match token.kind {
                    TokenKind::Keyword => 0,
                    TokenKind::Type => 1,
                    TokenKind::String => 2,
                    TokenKind::Number => 3,
                    TokenKind::Comment => 4,
                    TokenKind::Meta => 5,
                    TokenKind::Deleted => 6,
                };
                if let (Some(s), Some(e)) = (
                    buffer.iter_at_line_index(row as i32, token.range.start as i32),
                    buffer.iter_at_line_index(row as i32, token.range.end as i32),
                ) {
                    buffer.apply_tag(&self.syntax_tags[tag_idx], &s, &e);
                }
            }
        }
    }

    fn update_gutter_numbers(&self, line_count: i32) {
        let count = line_count.max(1) as usize;
        let width = count.to_string().len().max(2);
        // A non-scrolling text view's minimum width alone can clip multi-digit lines.
        let digits = self.gutter.create_pango_layout(Some(&"9".repeat(width)));
        self.gutter.set_width_request(
            self.gutter.left_margin() + digits.pixel_size().0 + self.gutter.right_margin(),
        );
        let mut buf = String::with_capacity(count * (width + 1));
        for n in 1..=count {
            if n > 1 {
                buf.push('\n');
            }
            use std::fmt::Write;
            let _ = write!(&mut buf, "{n:>width$}");
        }
        self.gutter.buffer().set_text(&buf);
    }

    fn rebuild_outline_view(self: &Rc<Self>) {
        while let Some(child) = self.outline_box.first_child() {
            self.outline_box.remove(&child);
        }
        let items = self.cached_outline.borrow().clone();
        for item in items {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            let title = gtk4::Label::builder()
                .label(&item.label)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .build();
            let line_lbl = gtk4::Label::new(Some(&format!(":{}", item.line)));
            line_lbl.add_css_class("local-preview-outline-line");
            row.append(&title);
            row.append(&line_lbl);
            let btn = gtk4::Button::builder().child(&row).build();
            btn.add_css_class("local-preview-outline-item");
            if item.level > 1 {
                btn.set_margin_start(((item.level - 1).min(4) as i32) * 10);
            }
            let weak = Rc::downgrade(self);
            let target_line = item.line;
            btn.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    if panel.markdown_toggle.is_active() {
                        panel.markdown_toggle.set_active(false);
                    }
                    panel.jump_to(target_line, LineTarget::LineOnly, true);
                }
            });
            self.outline_box.append(&btn);
        }
    }

    fn rebuild_markdown_view(&self) {
        while let Some(child) = self.markdown_box.first_child() {
            self.markdown_box.remove(&child);
        }
        let source = self.cached_source.borrow().display.clone();
        for block in parse_markdown_blocks(source.as_str()) {
            match block {
                MdBlock::Heading { level, text } => {
                    let lbl = md_wrapped_label(&text);
                    lbl.add_css_class(match level {
                        1 => "local-preview-md-h1",
                        2 => "local-preview-md-h2",
                        _ => "local-preview-md-h3",
                    });
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Paragraph(text) => {
                    let lbl = md_wrapped_label(&text);
                    lbl.add_css_class("local-preview-md-body");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Bullet(text) => {
                    let lbl = md_wrapped_label(&format!("•  {text}"));
                    lbl.set_margin_start(8);
                    lbl.add_css_class("local-preview-md-body");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Task { checked, text } => {
                    let prefix = if checked { "☑" } else { "☐" };
                    let lbl = md_wrapped_label(&format!("{prefix}  {text}"));
                    lbl.set_margin_start(8);
                    lbl.add_css_class("local-preview-md-body");
                    if checked {
                        lbl.add_css_class("local-preview-md-task-done");
                    }
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Ordered { marker, text } => {
                    let lbl = md_wrapped_label(&format!("{marker}  {text}"));
                    lbl.set_margin_start(8);
                    lbl.add_css_class("local-preview-md-body");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Quote(text) => {
                    let lbl = md_wrapped_label(&text);
                    lbl.add_css_class("local-preview-md-quote");
                    self.markdown_box.append(&lbl);
                }
                MdBlock::Code { lang, code } => {
                    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                    card.add_css_class("local-preview-md-code");
                    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                    header.add_css_class("local-preview-md-code-header");
                    let lang_lbl = gtk4::Label::builder()
                        .label(if lang.is_empty() {
                            "code"
                        } else {
                            lang.as_str()
                        })
                        .xalign(0.0)
                        .hexpand(true)
                        .build();
                    lang_lbl.add_css_class("local-preview-md-code-lang");
                    let copy_btn = crate::immediate_button::with_label("Copy");
                    copy_btn.add_css_class("local-preview-md-copy");
                    let code_copy = code.clone();
                    copy_btn.connect_clicked(move |btn| {
                        if btn.is_mapped() {
                            btn.clipboard().set_text(&code_copy);
                            flash_copied(btn, "Copy");
                        }
                    });
                    header.append(&lang_lbl);
                    header.append(&copy_btn);
                    card.append(&header);
                    let code_lbl = highlighted_code_label(&code, &lang);
                    let code_scroll = gtk4::ScrolledWindow::builder()
                        .hscrollbar_policy(gtk4::PolicyType::Automatic)
                        .vscrollbar_policy(gtk4::PolicyType::Never)
                        .hexpand(true)
                        .child(&code_lbl)
                        .build();
                    card.append(&code_scroll);
                    self.markdown_box.append(&card);
                }
                MdBlock::Table { headers, rows } => {
                    let grid = gtk4::Grid::builder()
                        .column_spacing(4)
                        .row_spacing(2)
                        .hexpand(true)
                        .build();
                    grid.add_css_class("local-preview-md-table");
                    for (c, head) in headers.iter().enumerate() {
                        let lbl = md_wrapped_label(head);
                        lbl.add_css_class("local-preview-md-th");
                        grid.attach(&lbl, c as i32, 0, 1, 1);
                    }
                    for (r, row) in rows.iter().enumerate() {
                        for (c, cell) in row.iter().enumerate() {
                            let lbl = md_wrapped_label(cell);
                            lbl.add_css_class("local-preview-md-td");
                            grid.attach(&lbl, c as i32, (r + 1) as i32, 1, 1);
                        }
                    }
                    let table_scroll = gtk4::ScrolledWindow::builder()
                        .hscrollbar_policy(gtk4::PolicyType::Automatic)
                        .vscrollbar_policy(gtk4::PolicyType::Never)
                        .hexpand(true)
                        .child(&grid)
                        .build();
                    self.markdown_box.append(&table_scroll);
                }
                MdBlock::Rule => {
                    let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
                    self.markdown_box.append(&sep);
                }
            }
        }
    }

    fn show_status(&self, value: &str) {
        self.status.set_text(value);
        self.status.set_visible(!value.is_empty());
    }

    fn show_read_status(&self, value: &str) {
        self.show_read_banner(value, false);
    }

    fn show_read_banner(&self, value: &str, is_error: bool) {
        self.read_status.set_text(value);
        self.read_status.set_visible(!value.is_empty());
        if is_error {
            self.read_status.add_css_class("local-preview-banner-error");
        } else {
            self.read_status
                .remove_css_class("local-preview-banner-error");
        }
    }

    #[cfg(test)]
    fn selected_line(&self) -> Option<usize> {
        self.line_target().map(|(line, _)| line)
    }

    fn clear_source_range(&self) {
        let buffer = self.text.buffer();
        if buffer.has_selection() {
            buffer.place_cursor(&buffer.iter_at_mark(&buffer.get_insert()));
        }
    }

    // Resolve both actions from the same manual selection or highlighted
    // target, independent of whether the path is safe to copy.
    fn line_target(&self) -> Option<(usize, LineTarget)> {
        if !self.active.get() || !self.loaded.get() || !self.source_tools.get_visible() {
            return None;
        }
        let buffer = self.text.buffer();
        let selection = buffer.selection_bounds().and_then(|(start, end)| {
            // Preserve a column only for a selection within the same
            // highlighted line. A shortened drag supersedes an earlier range.
            if start.line() == end.line()
                && self.seek.get().is_some_and(|(line, target)| {
                    line == start.line() as usize + 1
                        && !matches!(target, LineTarget::ThroughLine(_))
                })
            {
                return None;
            }
            let position =
                |iter: gtk4::TextIter| (iter.line() as usize, iter.line_index() as usize);
            let (first, last) =
                crate::preview_navigation::selected_source_lines(position(start), position(end))?;
            Some((
                first,
                if first == last {
                    LineTarget::LineOnly
                } else {
                    LineTarget::ThroughLine(last)
                },
            ))
        });
        let (line, column) = selection.or(self.seek.get())?;
        let count = buffer.line_count() as usize;
        (line > 0 && (line..=count).contains(&column.last_line(line))).then_some((line, column))
    }

    fn location_prefix(&self, line: usize) -> Option<String> {
        if self.remote.is_some() || self.converted.get() {
            return None;
        }
        // The loaded target is exact, even after a literal-first fallback.
        // Display labels may escape bytes or truncate a long path.
        let target = self.target.try_borrow().ok()?;
        location_text(&target.as_ref()?.path, line)
    }

    fn selected_location(&self) -> Option<String> {
        let (line, column) = self.line_target()?;
        let prefix = self.location_prefix(line)?;
        // Walk the source map only when copying, never on every F3 step.
        let column = match column {
            LineTarget::ThroughLine(end) => return Some(format!("{prefix}-{end}")),
            LineTarget::Source(column) => Some(column),
            LineTarget::FindMatch if self.find_tools.is_visible() => self
                .matches
                .borrow()
                .active()
                .filter(|hit| hit.line == line)
                .and_then(|hit| self.cached_source.borrow().source_column(line, hit.start)),
            _ => None,
        };
        Some(match column {
            Some(column) => format!("{prefix}:{column}"),
            None => prefix,
        })
    }

    fn update_line_actions(&self) {
        fn describe(button: &gtk4::Button, label: &str, hint: &str) {
            if button.label().as_deref() != Some(label) {
                button.set_label(label);
            }
            if button.tooltip_text().as_deref() != Some(hint) {
                button.set_tooltip_text(Some(hint));
            }
        }
        if let Some(timeout) = self.line_feedback.take() {
            timeout.remove();
            self.copy_line.remove_css_class("local-preview-copied");
            self.copy_location.remove_css_class("local-preview-copied");
        }
        let visible = self.source_tools.get_visible();
        let target = self.line_target();
        self.copy_line.set_visible(visible);
        self.copy_line.set_sensitive(target.is_some());
        match target {
            Some((first, LineTarget::ThroughLine(last))) if last > first => describe(
                &self.copy_line,
                "Copy lines",
                &format!("Copy complete lines {first}–{last} without line numbers (Alt+L)"),
            ),
            _ => describe(
                &self.copy_line,
                "Copy line",
                "Copy the complete line without its number. Select multiple lines to copy them all (Alt+L).",
            ),
        }
        self.copy_location
            .set_visible(visible && self.remote.is_none() && !self.converted.get());
        let target = target.filter(|(line, _)| self.location_prefix(*line).is_some());
        self.copy_location.set_sensitive(target.is_some());
        if let Some((first, LineTarget::ThroughLine(last))) = target {
            describe(
                &self.copy_location,
                "Copy range",
                &format!(
                    "Copy the local path and lines {first}–{last} as path:{first}-{last} (Alt+C)"
                ),
            );
        } else {
            describe(&self.copy_location, "Copy location", "Copy the local path with the highlighted line and optional column. Select multiple lines to copy a range (Alt+C).");
        }
    }

    fn selected_source_lines(&self) -> Option<gtk4::glib::GString> {
        let (first, column) = self.line_target()?;
        if self
            .remote
            .as_ref()
            .is_some_and(|source| !(source.is_current)())
        {
            return None;
        }
        let last = column.last_line(first);
        let buffer = self.text.buffer();
        // Use displayed text, including escaped controls and internal line
        // breaks. Do not add a terminator or advance past an empty last row.
        let start = buffer.iter_at_line((first - 1) as i32)?;
        let mut end = buffer.iter_at_line((last - 1) as i32)?;
        if !end.ends_line() {
            end.forward_to_line_end();
        }
        Some(buffer.text(&start, &end, true))
    }

    fn open_find(&self) {
        // Capture the source selection before focusing Find transfers the
        // primary selection to the entry. Ignore selections in inactive views.
        self.find_input.cancel_preedit();
        let buffer = self.text.buffer();
        let selection = buffer
            .selection_bounds()
            .filter(|_| self.text.is_mapped() && self.text.is_focus());
        let Some((start, end)) = selection else {
            self.find.set_active(true);
            return;
        };
        self.cancel_scroll();
        // Update the query before opening the bar so it doesn't render
        // thousands of tags from a previous search only to remove them.
        if start.line() != end.line() || end.line_offset() - start.line_offset() > MAX_FIND_CHARS {
            self.find_query.set_text("");
            self.find.set_active(true);
            self.find_count.set_text(FIND_LIMIT_HINT);
            self.find_count.set_visible(true);
            return;
        }
        let query = buffer.text(&start, &end, true);
        if self.find_query.text() != query {
            self.find_query.set_text(&query);
        }
        let hit = Occurrence {
            line: start.line() as usize + 1,
            start: start.line_index() as usize,
            end: end.line_index() as usize,
        };
        let selected = self.matches.borrow_mut().select(hit);
        self.find.set_active(true);
        if selected {
            self.reveal_match(hit);
        } else {
            self.update_active_match();
        }
    }

    fn update_matches(&self) {
        let query = self.find_query.text();
        let mut matches = self.matches.borrow_mut();
        // A Markdown reload can replace the source while Rendered is open.
        // Keep the index current even while its highlights are hidden.
        if query.is_empty()
            || invalid_find_query(&query)
            || self.cached_source.borrow().display.is_empty()
        {
            matches.update_with_options("", "", true, false);
        } else {
            let source = self.cached_source.borrow();
            matches.update_with_options(
                &source.display,
                query.as_str(),
                self.match_case.is_active(),
                self.whole_word.is_active(),
            );
        }
        drop(matches);
        self.update_match_tags();
    }

    fn tag_occurrence(&self, buffer: &gtk4::TextBuffer, tag: &gtk4::TextTag, hit: Occurrence) {
        let line = (hit.line - 1) as i32;
        if let (Some(start), Some(end)) = (
            buffer.iter_at_line_index(line, hit.start as i32),
            buffer.iter_at_line_index(line, hit.end as i32),
        ) {
            buffer.apply_tag(tag, &start, &end);
        }
    }

    fn update_match_tags(&self) {
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        buffer.remove_tag(&self.match_tag, &start, &end);
        if self.find_tools.is_visible() {
            let matches = self.matches.borrow();
            // Adjacent highlights share one GTK tag range. Keep the original
            // hits separate for stepping and the active highlight.
            for run in matches
                .hits(None)
                .chunk_by(|a, b| a.line == b.line && a.end == b.start)
            {
                let mut span = run[0];
                span.end = run[run.len() - 1].end;
                self.tag_occurrence(&buffer, &self.match_tag, span);
            }
        }
        self.update_active_match();
    }

    fn update_active_match(&self) {
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        buffer.remove_tag(&self.active_match_tag, &start, &end);
        let matches = self.matches.borrow();
        if self.find_tools.is_visible() {
            if let Some(hit) = matches.active() {
                self.tag_occurrence(&buffer, &self.active_match_tag, hit);
            }
        }
        let query = self.find_query.text();
        self.find_previous.set_sensitive(!matches.is_empty());
        self.find_next.set_sensitive(!matches.is_empty());
        self.find_count.set_visible(!query.is_empty());
        if invalid_find_query(&query) {
            self.find_count.set_text(FIND_LIMIT_HINT);
        } else if !query.is_empty() {
            self.find_count.set_text(&matches.status());
        }
    }

    fn find_step(&self, previous: bool) {
        if !self.active.get() || !self.find_tools.is_visible() || self.find_input.resume_preedit() {
            return;
        }
        let mut matches = self.matches.borrow_mut();
        let origin = if matches.active().is_none() && !matches.is_empty() {
            self.seek.get().map(|(line, column)| {
                let byte = match column {
                    LineTarget::Source(n) => self
                        .cached_source
                        .borrow()
                        .column_bytes(line, n)
                        .ok()
                        // An escaped scalar spans multiple displayed characters.
                        // Include hits anywhere in the starting source column.
                        .map(|r| if previous { r.end - 1 } else { r.start }),
                    _ => None,
                };
                (line, byte.unwrap_or(if previous { usize::MAX } else { 0 }))
            })
        } else {
            None
        };
        let hit = matches.step(origin, previous);
        drop(matches);
        if let Some(hit) = hit {
            self.reveal_match(hit);
        }
    }

    fn reveal_match(&self, hit: Occurrence) {
        self.jump_to(hit.line, LineTarget::FindMatch, false);
        self.update_active_match();
        self.scroll_to_line(
            (hit.line - 1) as i32,
            ScrollTarget::DisplayByte(hit.start),
            None,
        );
    }

    fn invalidate_remote_source(&self) {
        self.loading.set(false);
        self.loaded.set(false);
        self.reload.set_sensitive(false);
        self.body.set_visible(false);
        self.text.buffer().set_text("");
        self.gutter.buffer().set_text("");
        self.cached_source.take();
        self.cached_outline.borrow_mut().clear();
        while let Some(child) = self.markdown_box.first_child() {
            self.markdown_box.remove(&child);
        }
        while let Some(child) = self.outline_box.first_child() {
            self.outline_box.remove(&child);
        }
        self.texture.replace(None);
        self.picture.set_paintable(None::<&gtk4::gdk::Texture>);
        self.source_tools.set_visible(false);
        self.find_tools.set_visible(false);
        self.zoom_bar.set_visible(false);
        self.wrap_toggle.set_visible(false);
        self.markdown_toggle.set_visible(false);
        self.outline_toggle.set_visible(false);
        self.outline_scroll.set_visible(false);
        self.meta.set_visible(false);
        self.copy_path.set_sensitive(false);
        self.copy_text.set_sensitive(false);
        self.update_line_actions();
        self.show_read_status("Files source changed. Remote response discarded.");
    }

    fn read(self: &Rc<Self>) {
        self.read_page(self.page.get());
    }

    fn read_page(self: &Rc<Self>, page: usize) {
        // A known or prepared terminal path alone never authorizes a read.
        // Only the confirmation button grants retries on this frozen target.
        if !self.active.get() || !self.read_approved.get() || self.loading.get() {
            return;
        }
        if self
            .remote
            .as_ref()
            .is_some_and(|source| !(source.is_current)())
        {
            self.invalidate_remote_source();
            return;
        }
        let Some(target) = self.target.borrow().clone() else {
            return;
        };
        if READER_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            if self.codex && !self.loaded.get() {
                // A just-retired panel can still be finishing a bounded decode.
                // Retry only while this request owns the visible sidebar.
                self.loading.set(true);
                self.reload.set_sensitive(false);
                self.show_read_status("Waiting for the previous preview…");
                let weak = Rc::downgrade(self);
                gtk4::glib::timeout_add_local_once(Duration::from_millis(100), move || {
                    if let Some(panel) = weak.upgrade().filter(|p| p.active.get()) {
                        panel.loading.set(false);
                        panel.read_page(page);
                    }
                });
            } else {
                self.show_read_status("Another preview is still reading. Try again shortly.");
            }
            return;
        }
        self.loading.set(true);
        // A one-page reload can leave focus on Reload. Move it inside the
        // preview before GTK disables either action and drops its key events.
        if self.reload.is_focus() || self.open_default.is_focus() {
            self.close.grab_focus();
        }
        self.open_default.set_sensitive(false);
        let document = self.document;

        // Reload leaves the same GtkText delegates mapped. A pending commit
        // from the previous snapshot must not change the next query or line.
        self.find_input.cancel_preedit();
        self.line_input.cancel_preedit();
        self.approval.set_visible(false);
        self.tools.set_visible(true);
        self.reload.set_sensitive(false);
        self.show_read_status(if self.remote.is_some() {
            if self.loaded.get() {
                "Reloading remote file…"
            } else {
                "Reading remote file…"
            }
        } else if self.loaded.get() {
            "Reloading local file…"
        } else {
            "Reading local file…"
        });

        let remote_host = self.remote.as_ref().map(|source| source.host.clone());
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if std::thread::Builder::new()
            .name("local-file-preview".into())
            .spawn(move || {
                struct ReleaseReader;
                impl Drop for ReleaseReader {
                    fn drop(&mut self) {
                        READER_BUSY.store(false, Ordering::Release);
                    }
                }
                let _reader = ReleaseReader;
                if document {
                    let result = load_document(target.path, page);
                    // The UI may start a coalesced follow-up as soon as it receives this.
                    drop(_reader);
                    let _ = tx.send(result);
                    return;
                }
                let result = if let Some(host) = remote_host {
                    let is_image = target
                        .path
                        .extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| {
                            ["png", "jpg", "jpeg"]
                                .iter()
                                .any(|ext| s.eq_ignore_ascii_case(ext))
                        });
                    let limit = if is_image {
                        crate::local_preview_image::MAX_IMAGE_BYTES
                    } else {
                        crate::local_preview_file::MAX_BYTES
                    };
                    crate::remote_fs::read_preview(&host, &target.path, limit as usize).and_then(
                        |bytes| {
                            let content = if is_image {
                                crate::local_preview_image::decode(&bytes)
                                    .map(PreviewContent::Image)
                            } else {
                                crate::local_preview_file::source_text(bytes)
                                    .map(PreviewContent::Text)
                            }?;
                            Ok(LoadedPreview {
                                path: target.path,
                                content,
                                location: None,
                            })
                        },
                    )
                } else if matches!(target.mode, ReadMode::LiteralFirst) {
                    reader::read_reference(&target.path)
                } else {
                    read_exact(&target.path).map(|content| LoadedPreview {
                        path: target.path,
                        content,
                        location: target.mode.location().map(SourcePosition::Point),
                    })
                };
                let _ = tx.send(result.map(PreviewSnapshot::single));
            })
            .is_err()
        {
            READER_BUSY.store(false, Ordering::Release);
            self.finish(Err(std::io::Error::other(
                "Could not start the preview reader",
            )));
            return;
        }

        let weak = Rc::downgrade(self);
        gtk4::glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(panel) = weak.upgrade().filter(|panel| panel.active.get()) else {
                return gtk4::glib::ControlFlow::Break;
            };
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    return gtk4::glib::ControlFlow::Continue;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err(std::io::Error::other("Preview reader stopped"))
                }
            };
            if panel
                .remote
                .as_ref()
                .is_some_and(|source| !(source.is_current)())
            {
                panel.invalidate_remote_source();
            } else {
                panel.finish(result);
            }
            gtk4::glib::ControlFlow::Break
        });
    }

    fn launch_default(self: &Rc<Self>, path: &std::path::Path) {
        self.open_error.set_visible(false);
        let serial = self.open_serial.get().wrapping_add(1);
        self.open_serial.set(serial);
        let request = match crate::codex_document::open_default(path) {
            Ok(request) => request,
            Err(error) => {
                self.open_error.set_text(&error);
                self.open_error.set_visible(true);
                return;
            }
        };
        // Some desktops wait for the viewer to close. Don't keep a retired
        // panel alive or let a late result replace a newer launch.
        let weak = Rc::downgrade(self);
        gtk4::glib::spawn_future_local(async move {
            let mut ms = 100;
            loop {
                gtk4::glib::timeout_future(Duration::from_millis(ms)).await;
                let Some(panel) = weak
                    .upgrade()
                    .filter(|p| p.active.get() && p.open_serial.get() == serial)
                else {
                    break;
                };
                if let Some(result) = request.poll() {
                    if let Err(error) = result {
                        panel.open_error.set_text(&error);
                        panel.open_error.set_visible(true);
                    }
                    break;
                }
                ms = (ms * 2).min(2000);
            }
        });
    }

    fn editing_page(&self) -> bool {
        self.page_number
            .delegate()
            .and_downcast::<gtk4::Text>()
            .is_some_and(|text| text.is_focus())
    }

    fn navigation_page(&self) -> usize {
        self.requested_page.get().unwrap_or_else(|| self.page.get())
    }

    fn request_page(self: &Rc<Self>, page: usize) {
        if !self.active.get() || !self.read_approved.get() || page >= self.page_count.get() {
            return;
        }
        if !self.loading.get() {
            self.read_page(page);
        }
        if self.loading.get() {
            self.requested_page.set(Some(page));
            self.update_page_controls(page, self.page_count.get());
            self.show_read_status(&format!("Loading page {}…", page + 1));
        } else {
            // Another panel may have taken the reader between two requests.
            self.update_page_controls(self.page.get(), self.page_count.get());
            self.reset_page_number();
        }
    }

    fn reset_page_number(&self) {
        self.set_page_number(self.navigation_page());
    }

    fn set_page_number(&self, page: usize) {
        let value = (page + 1).to_string();
        // Replacing an unchanged value can clear the primary selection on X11.
        if self.page_number.text().as_str() != value {
            self.page_number.set_text(&value);
        }
        self.page_number.remove_css_class("error");
    }

    fn select_page_number(self: &Rc<Self>) {
        // Wait until GTK has placed the caret and finished the current redraw.
        let weak = Rc::downgrade(self);
        let value = self.page_number.text();
        gtk4::glib::idle_add_local_once(move || {
            if let Some(panel) = weak
                .upgrade()
                .filter(|p| p.active.get() && p.editing_page() && p.page_number.text() == value)
            {
                panel.page_number.select_region(0, -1);
            }
        });
    }

    fn page_shortcut(self: &Rc<Self>, key: gtk4::gdk::Key, mods: gtk4::gdk::ModifierType) -> bool {
        use gtk4::gdk::{Key, ModifierType};
        if !self.active.get() {
            return false;
        }
        let count = self.page_count.get();
        let mods = mods & gtk4::accelerator_get_default_mod_mask();
        let jump = mods == ModifierType::CONTROL_MASK && matches!(key, Key::j | Key::J);
        if jump && self.codex && self.document && self.loading.get() && !self.loaded.get() {
            // Close has the initial focus. Route a fast Ctrl+J, number and
            // Enter into the entry even before the decoder knows the total.
            self.page_label.set_text("/ …");
            self.previous_page.set_sensitive(false);
            self.next_page.set_sensitive(false);
            self.page_controls.set_visible(true);
        } else if count < 2 || !self.page_controls.is_mapped() {
            return false;
        }
        if jump {
            self.submit_on_load.set(false);
            self.page_number.grab_focus();
            self.page_number.select_region(0, -1);
            return true;
        }
        if mods != ModifierType::ALT_MASK {
            return false;
        }
        let page = self.navigation_page();
        let next = match key {
            Key::Home | Key::KP_Home => 0,
            Key::End | Key::KP_End => count - 1,
            Key::Page_Up | Key::KP_Page_Up => page.saturating_sub(1),
            Key::Page_Down | Key::KP_Page_Down => (page + 1).min(count - 1),
            _ => return false,
        };
        self.set_page_number(next);
        if page != next {
            self.request_page(next);
        }
        true
    }

    fn update_page_controls(self: &Rc<Self>, page: usize, pages: usize) {
        // GTK drops focus when the clicked button becomes insensitive at a
        // boundary. Keep Escape and Ctrl+O in this preview, but never steal
        // focus back if the user moved elsewhere during the asynchronous read.
        let at_start = page == 0;
        let at_end = page + 1 == pages;
        let move_focus =
            (at_start && self.previous_page.is_focus()) || (at_end && self.next_page.is_focus());
        let move_focus = move_focus || (pages == 1 && self.editing_page());
        self.page_count.set(pages);
        self.page_number
            .set_width_chars(pages.to_string().len().max(3) as i32);
        // A read can finish while the user is typing a new jump.
        if !self.editing_page() || self.page_number.text().is_empty() {
            self.set_page_number(page);
            if self.editing_page() {
                self.select_page_number();
            }
        }
        self.page_controls.set_visible(pages > 1);
        self.previous_page.set_sensitive(!at_start);
        self.next_page.set_sensitive(!at_end);
        self.page_label.set_text(&format!("/ {pages}"));
        if move_focus {
            if pages == 1 {
                self.reload.grab_focus();
            } else if at_end {
                self.previous_page.grab_focus();
            } else {
                self.next_page.grab_focus();
            }
        }
    }

    fn finish(self: &Rc<Self>, result: std::io::Result<PreviewSnapshot>) {
        let submit = self.submit_on_load.replace(false);
        let requested = self.requested_page.take();
        self.loading.set(false);
        self.reload.set_sensitive(true);
        self.open_default
            .set_sensitive(self.remote.is_none() && self.read_approved.get());
        let PreviewSnapshot {
            preview,
            label,
            page,
            pages,
        } = match result {
            Ok(preview) => preview,
            Err(error) => {
                if requested.is_some() {
                    self.update_page_controls(self.page.get(), self.page_count.get());
                } else if !self.loaded.get() && self.page_controls.is_visible() {
                    self.update_page_controls(0, 1);
                }
                self.reset_page_number();
                let description = match error.kind() {
                    std::io::ErrorKind::NotFound => {
                        if self.remote.is_some() {
                            "Remote file not found".into()
                        } else {
                            "Local file not found".into()
                        }
                    }
                    std::io::ErrorKind::PermissionDenied => {
                        if self.remote.is_some() {
                            "Permission denied reading the remote file".into()
                        } else {
                            "Permission denied reading the local file".into()
                        }
                    }
                    _ => error.to_string(),
                };
                if self.loaded.get() {
                    self.show_read_banner(
                        &format!("Reload failed. Showing the last preview.\n{description}"),
                        true,
                    );
                } else {
                    self.reload.set_label("Retry");
                    self.show_read_banner(&description, true);
                }
                return;
            }
        };
        // Skip superseded frames. A shortened document may have fallen back
        // to its cover, in which case the old destination is no longer valid.
        if let Some(next) = requested.filter(|&n| n != page && pages >= self.page_count.get()) {
            drop(preview);
            self.request_page(next);
            return;
        }
        if pages < self.page_count.get() {
            self.set_page_number(page);
        }
        let changed_page = self.page.replace(page) != page;
        if changed_page {
            self.seek.set(None);
            self.line.set_text("");
            self.image_scroll.vadjustment().set_value(0.0);
            self.image_scroll.hadjustment().set_value(0.0);
        }
        self.update_page_controls(page, pages);
        self.converted.set(!label.is_empty() && label != "Source");
        let previous = self
            .loaded
            .get()
            .then(|| self.body.visible_child_name())
            .flatten();
        self.show_read_status("");
        self.reload.set_label("Reload");
        self.show_path(&preview.path);
        let lang = Language::detect(&preview.path);
        let lang_label = lang.label(&preview.path);
        let ext_upper = preview
            .path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "IMAGE".into());
        self.loaded.set(true);
        self.copy_path.set_sensitive(true);
        self.target.replace(Some(ReadTarget::exact(preview.path)));
        self.body.set_visible(true);
        match preview.content {
            PreviewContent::Text(document) => {
                let source = document.display.as_str();
                let same_kind =
                    !changed_page && matches!(previous.as_deref(), Some("source" | "markdown"));
                let buffer = self.text.buffer();
                let changed = !same_kind || self.cached_source.borrow().display != source;
                let anchor = if same_kind && changed {
                    let y = self.text.visible_rect().y();
                    let (line, top) = self.text.line_at_y(y);
                    let x = self.text.hadjustment().map_or(0.0, |scroll| scroll.value());
                    Some((line.line(), x, f64::from(y - top)))
                } else {
                    None
                };
                self.is_markdown.set(lang.is_markdown());
                self.markdown_toggle
                    .set_visible(lang.is_markdown() && !source.is_empty());
                if !lang.is_markdown() {
                    self.markdown_toggle.set_active(false);
                }
                let showing_md = self.markdown_toggle.is_active() && lang.is_markdown();
                self.body
                    .set_visible_child_name(if showing_md { "markdown" } else { "source" });
                self.zoom_bar.set_visible(false);
                self.texture.replace(None);
                self.picture.set_paintable(None::<&gtk4::gdk::Texture>);
                self.copy_text.set_visible(!source.is_empty());
                self.wrap_toggle
                    .set_visible(!source.is_empty() && !showing_md);
                self.source_tools
                    .set_visible(!source.is_empty() && !showing_md);
                self.find_tools
                    .set_visible(!source.is_empty() && !showing_md && self.find.is_active());
                let byte_size = format_byte_size(source.len());
                if changed {
                    self.cancel_scroll();
                    let outline = extract_outline(source, lang);
                    let has_outline = !outline.is_empty();
                    *self.cached_outline.borrow_mut() = outline;
                    self.outline_toggle.set_visible(has_outline);
                    if !has_outline {
                        self.outline_toggle.set_active(false);
                        self.outline_scroll.set_visible(false);
                    } else if self.outline_toggle.is_active() {
                        self.rebuild_outline_view();
                    }
                    buffer.set_text(source);
                    self.apply_syntax_highlighting(source, lang);
                    self.update_gutter_numbers(buffer.line_count());
                }
                // A literal escape and an escaped control look identical but
                // have different source columns. Refresh the map on every read.
                let empty = source.is_empty();
                self.cached_source.replace(document);
                if changed && showing_md {
                    self.rebuild_markdown_view();
                }
                self.set_meta_chips(&[
                    (
                        if label.is_empty() || label == "Source" {
                            lang_label
                        } else {
                            &label
                        },
                        true,
                    ),
                    (&byte_size, false),
                ]);
                let target = preview
                    .location
                    .map(|position| match position {
                        SourcePosition::Point(location) => (
                            location.line,
                            location
                                .column
                                .map_or(LineTarget::LineOnly, LineTarget::Reported),
                        ),
                        SourcePosition::Lines { first, last } => {
                            (first, LineTarget::ThroughLine(last))
                        }
                    })
                    .or(self.seek.get());
                if empty {
                    self.seek.set(None);
                    self.line.set_text("");
                    self.show_status("Empty file");
                } else if let Some((line, column)) = target {
                    // Revalidate positions against the new source map without
                    // clearing a manual selection when the text is unchanged.
                    self.highlight_target(line, column, !same_kind);
                } else {
                    self.show_status(&format!("{} lines", buffer.line_count()));
                }
                if let Some((line, x, offset)) = anchor.filter(|_| !empty) {
                    self.scroll_to_line(
                        line.min(buffer.line_count() - 1),
                        ScrollTarget::Offset(x),
                        Some(offset),
                    );
                }
                self.update_matches();
            }
            PreviewContent::Image(image) => {
                // Hiding the focused Find entry or text view drops GTK key events.
                // Move focus before hiding it, only if the user is still here.
                if matches!(previous.as_deref(), Some("source" | "markdown"))
                    && self.owns_focus()
                    && !self.editing_page()
                    && !self.previous_page.is_focus()
                    && !self.next_page.is_focus()
                {
                    self.close.grab_focus();
                }
                self.find.set_active(false);
                self.is_markdown.set(false);
                self.markdown_toggle.set_active(false);
                self.markdown_toggle.set_visible(false);
                self.outline_toggle.set_active(false);
                self.outline_toggle.set_visible(false);
                self.outline_scroll.set_visible(false);
                self.cached_source.take();
                self.cached_outline.borrow_mut().clear();
                self.wrap_toggle.set_visible(false);
                self.body.set_visible_child_name("image");
                self.cancel_scroll();
                self.text.buffer().set_text("");
                self.gutter.buffer().set_text("");
                self.copy_text.set_visible(false);
                self.seek.set(None);
                self.source_tools.set_visible(false);
                self.find_tools.set_visible(false);
                self.update_matches();
                let dims = format!("{} × {} px", image.width, image.height);
                self.set_meta_chips(&[
                    (if label.is_empty() { &ext_upper } else { &label }, true),
                    (&dims, false),
                ]);
                let bytes = gtk4::glib::Bytes::from_owned(image.pixels);
                let texture = gtk4::gdk::MemoryTexture::new(
                    image.width as i32,
                    image.height as i32,
                    gtk4::gdk::MemoryFormat::R8g8b8a8,
                    &bytes,
                    image.width as usize * 4,
                );
                self.texture.replace(Some(texture.upcast()));
                self.zoom_bar.set_visible(true);
                self.resize_image();
                self.show_status(&format!("{} × {} pixels", image.width, image.height));
            }
        }
        self.update_line_actions();
        if submit && pages > 1 && self.editing_page() {
            self.page_number.emit_activate();
        }
    }

    fn jump_from_entry(&self) {
        if !self.active.get() || !self.source_tools.is_visible() || self.line_input.resume_preedit()
        {
            return;
        }
        match parse_jump(&self.line.text()) {
            Some((line, column)) => self.jump_to(line, column, true),
            None => self.reject_jump(
                "Enter a positive line, line:column or range, for example 42, 42:8 or 42-46.",
            ),
        }
    }

    fn clear_highlight(&self) {
        self.cancel_scroll();
        let Some((_, column)) = self.seek.take() else {
            return;
        };
        let buffer = self.text.buffer();
        let (start, end) = buffer.bounds();
        buffer.remove_tag(&self.highlight, &start, &end);
        if matches!(column, LineTarget::Source(_)) {
            buffer.remove_tag(&self.column_tag, &start, &end);
        }
    }

    fn reject_jump(&self, message: &str) {
        self.clear_source_range();
        self.clear_active_match();
        self.clear_highlight();
        self.update_line_actions();
        self.show_status(message);
    }

    fn clear_active_match(&self) {
        if self.matches.borrow().active().is_some() {
            self.matches.borrow_mut().clear_active();
            self.update_active_match();
        }
    }

    fn jump_to(&self, line: usize, column: LineTarget, reveal: bool) {
        self.clear_source_range();
        self.highlight_target(line, column, reveal);
    }

    fn highlight_target(&self, line: usize, column: LineTarget, reveal: bool) {
        let buffer = self.text.buffer();
        let count = buffer.line_count() as usize;
        let last = column.last_line(line);
        let location = match column {
            LineTarget::LineOnly | LineTarget::FindMatch => format!("Line {line}"),
            LineTarget::ThroughLine(last) => format!("Lines {line}–{last}"),
            LineTarget::Reported(n) => format!("Line {line}, column {n} (reported)"),
            LineTarget::Source(n) => format!("Line {line}, column {n}"),
        };
        if !(1..=count).contains(&line) || !(line..=count).contains(&last) {
            self.reject_jump(&format!(
                "{location} is outside this file. Choose 1–{count}."
            ));
            return;
        }
        let (entry, hit) = if let LineTarget::Source(n) = column {
            let range = match self.cached_source.borrow().column_bytes(line, n) {
                Ok(range) => range,
                Err(0) => {
                    return self.reject_jump(&format!(
                        "Line {line} is empty. Enter {line} without a column."
                    ))
                }
                Err(length) => {
                    return self.reject_jump(&format!(
                        "Column {n} is outside line {line}. Choose 1–{length}."
                    ))
                }
            };
            let hit = Occurrence {
                line,
                start: range.start,
                end: range.end,
            };
            (format!("{line}:{n}"), Some(hit))
        } else if matches!(column, LineTarget::ThroughLine(_)) {
            (format!("{line}-{last}"), None)
        } else {
            (line.to_string(), None)
        };
        // Explicit jumps, outline entries and line clicks establish a new
        // Find origin instead of continuing from an unrelated old match.
        if column != LineTarget::FindMatch {
            self.clear_active_match();
        }
        self.clear_highlight();
        if let Some(start) = buffer.iter_at_line((line - 1) as i32) {
            // GTK lines are zero-based. The next line starts just after the
            // inclusive range, so empty lines also receive the full-line tint.
            let end = if last == count {
                buffer.end_iter()
            } else {
                buffer
                    .iter_at_line(last as i32)
                    .unwrap_or_else(|| buffer.end_iter())
            };
            buffer.apply_tag(&self.highlight, &start, &end);
            if let Some(hit) = hit {
                self.tag_occurrence(&buffer, &self.column_tag, hit);
            }
            if reveal {
                let target = hit.map_or(ScrollTarget::Offset(0.0), |hit| {
                    ScrollTarget::DisplayByte(hit.start)
                });
                self.scroll_to_line(start.line(), target, None);
            }
            self.seek.set(Some((line, column)));
            self.update_line_actions();
            self.line.set_text(&entry);
            self.show_status(&format!("{location} · {count} lines"));
        }
    }

    fn cancel_scroll(&self) {
        if let Some(callback) = self.pending_scroll.borrow_mut().take() {
            callback.remove();
        }
    }

    fn retire(&self) {
        self.active.set(false);
        self.loaded.set(false);
        self.copy_path.set_sensitive(false);
        self.copy_text.set_sensitive(false);
        self.update_line_actions();
        self.cancel_scroll();
    }

    fn scroll_to_line(&self, line: i32, target: ScrollTarget, offset: Option<f64>) {
        self.cancel_scroll();
        // The adjustment describes a partially validated layout just after a
        // buffer replacement. Wait for the target row to have real geometry.
        let ticks = Cell::new(0);
        let callback = self.text.add_tick_callback(move |view, _| {
            let Some(scroll) = view.vadjustment() else {
                return gtk4::glib::ControlFlow::Break;
            };
            // Tick precedes allocation. Let pending wrap/gutter changes settle
            // before measuring a character's position within a long line.
            if matches!(target, ScrollTarget::DisplayByte(_)) && ticks.get() == 0 {
                ticks.set(1);
                return gtk4::glib::ControlFlow::Continue;
            }
            // Wrapped columns may be several screens below the line start.
            let (y, height, x) = match target {
                ScrollTarget::Offset(x) => {
                    let Some(iter) = view.buffer().iter_at_line(line) else {
                        return gtk4::glib::ControlFlow::Break;
                    };
                    let (y, height) = view.line_yrange(&iter);
                    (y, height, x)
                }
                ScrollTarget::DisplayByte(index) => {
                    let Some(hit) = view.buffer().iter_at_line_index(line, index as i32) else {
                        return gtk4::glib::ControlFlow::Break;
                    };
                    let rect = view.iter_location(&hit);
                    let x = f64::from(rect.x()) - f64::from(view.visible_rect().width()) * 0.2;
                    (rect.y(), rect.height(), x)
                }
            };
            if scroll.page_size() <= 1.0 || height <= 0 || f64::from(y + height) > scroll.upper() {
                ticks.set(ticks.get() + 1);
                return if ticks.get() < 30 {
                    gtk4::glib::ControlFlow::Continue
                } else {
                    gtk4::glib::ControlFlow::Break
                };
            }
            let limit = (scroll.upper() - scroll.page_size()).max(0.0);
            let offset = offset.unwrap_or_else(|| -scroll.page_size() * 0.12);
            scroll.set_value((f64::from(y) + offset).clamp(0.0, limit));
            if let Some(horizontal) = view.hadjustment() {
                horizontal.set_value(x.max(0.0));
            }
            gtk4::glib::ControlFlow::Break
        });
        self.pending_scroll.replace(Some(callback));
    }

    fn image_axes(&self) -> [gtk4::Adjustment; 2] {
        [
            self.image_scroll.hadjustment(),
            self.image_scroll.vadjustment(),
        ]
    }

    fn resize_image(&self) {
        let texture = self.texture.borrow();
        let Some(texture) = texture.as_ref() else {
            return;
        };
        let zoom = ImageZoom::OPTIONS
            .get(self.zoom.selected() as usize)
            .copied()
            .unwrap_or_default();
        let policy = if zoom == ImageZoom::Fit {
            gtk4::PolicyType::Never
        } else {
            gtk4::PolicyType::Automatic
        };
        self.image_scroll.set_policy(policy, policy);
        self.picture.set_can_shrink(zoom == ImageZoom::Fit);
        let scale = zoom.scale().unwrap_or(1.0) / self.picture.scale_factor().max(1) as f32;
        let width = (texture.width() as f32 * scale).round().max(1.0);
        let height = (texture.height() as f32 * scale).round().max(1.0);
        // The snapshot draws the same texture into a paintable whose intrinsic
        // size is the zoomed size. This also lets GtkPicture shrink below 100%.
        let snapshot = gtk4::Snapshot::new();
        let rect = gtk4::graphene::Rect::new(0.0, 0.0, width, height);
        if zoom.is_pixelated() {
            snapshot.append_scaled_texture(texture, gtk4::gsk::ScalingFilter::Nearest, &rect);
        } else {
            snapshot.append_texture(texture, &rect);
        }
        let paintable = snapshot.to_paintable(Some(&gtk4::graphene::Size::new(width, height)));
        self.picture.set_paintable(paintable.as_ref());
    }
}

fn display_path(path: &Path) -> String {
    crate::file_tree::display_full_path(path)
}

fn location_text(path: &Path, line: usize) -> Option<String> {
    if !path.is_absolute() || line == 0 {
        return None;
    }
    let path = path.to_str()?;
    if path.chars().any(|c| {
        c.is_control() || jterm_core::review_input::is_terminal_visual_spoofing_character(c)
    }) {
        return None;
    }
    Some(format!("{path}:{line}"))
}

impl PreviewState {
    fn observe_stack(self: &Rc<Self>, stack: &gtk4::Stack) {
        let state = Rc::downgrade(self);
        stack.connect_visible_child_name_notify(move |stack| {
            if stack.visible_child_name().as_deref() == Some(PAGE) {
                return;
            }
            if let Some(state) = state.upgrade() {
                let retired = state.current.borrow_mut().take();
                if let Some(retired) = retired {
                    state.restore.borrow_mut().take();
                    retired.retire();
                    stack.remove(&retired.root);
                }
            }
        });
    }
}

impl PreviewState {
    fn present_source(
        self: &Rc<Self>,
        stack: &gtk4::Stack,
        target: ReadTarget,
        remote: Option<RemoteSource>,
    ) -> Rc<PreviewPanel> {
        let from_terminal = target.is_terminal_reference();
        if stack.visible_child_name().as_deref() != Some(PAGE) {
            *self.previous.borrow_mut() = stack
                .visible_child_name()
                .map(|name| name.to_string())
                .unwrap_or_else(|| "overview".into());
        }
        let retired = self.current.borrow_mut().take();
        if let Some(retired) = retired {
            retired.retire();
            stack.remove(&retired.root);
        }
        let weak_state = Rc::downgrade(self);
        let weak_stack = stack.downgrade();
        let panel = PreviewPanel::new(target, remote, move |panel| {
            if let (Some(state), Some(stack)) = (weak_state.upgrade(), weak_stack.upgrade()) {
                let still_current = state
                    .current
                    .borrow()
                    .as_ref()
                    .is_some_and(|current| Rc::ptr_eq(current, panel));
                if still_current {
                    state.close(&stack);
                }
            }
        });
        stack.add_named(&panel.root, Some(PAGE));
        self.current.replace(Some(panel.clone()));
        stack.set_visible_child_name(PAGE);
        if !from_terminal {
            panel.read();
        }
        panel
    }

    fn close(&self, stack: &gtk4::Stack) {
        let retired = self.current.borrow_mut().take();
        let focus_origin = retired
            .as_ref()
            .filter(|panel| panel.owns_focus())
            .and_then(|panel| panel.focus_origin.upgrade());
        if let Some(retired) = retired {
            let previous = self.previous.borrow();
            if stack.child_by_name(&previous).is_some() {
                stack.set_visible_child_name(&previous);
            }
            retired.retire();
            stack.remove(&retired.root);
        }
        if let Some(restore) = self.restore.borrow_mut().take() {
            restore();
        }
        if let Some(origin) =
            focus_origin.filter(|origin| origin.is_mapped() && origin.root() == stack.root())
        {
            origin.grab_focus();
        }
    }
}

fn show_candidate(
    ui: &Rc<PreviewUi>,
    state: &Rc<PreviewState>,
    origin: &gtk4::Widget,
    target: ReadTarget,
) {
    if state.restore.borrow().is_none() {
        *state.restore.borrow_mut() = Some((ui.capture)());
    }
    let panel = state.present_source(&ui.side_stack, target, None);
    panel.focus_origin.set(Some(origin));
    ui.side_stack.set_visible(true);
    (ui.show)();
}

pub(crate) fn install(
    window: &gtk4::Widget,
    stack: &gtk4::Stack,
    show: impl Fn() + 'static,
    capture: impl Fn() -> Box<dyn Fn()> + 'static,
) -> Box<dyn Fn(PathBuf, Option<RemoteSource>)> {
    let ui = Rc::new(PreviewUi {
        side_stack: stack.clone(),
        show: Box::new(show),
        capture: Box::new(capture),
    });
    let state = Rc::new(PreviewState::default());
    state.observe_stack(stack);
    let preview_ui = Rc::downgrade(&ui);
    let preview_state = Rc::downgrade(&state);
    CONVERSATION_PREVIEWS.with(|owners| {
        let mut owners = owners.borrow_mut();
        owners.retain(|(window, _)| window.upgrade().is_some());
        owners.push((
            window.downgrade(),
            Rc::new(move |origin, target| {
                let (Some(ui), Some(state)) = (preview_ui.upgrade(), preview_state.upgrade())
                else {
                    return;
                };
                show_candidate(&ui, &state, origin, target);
            }),
        ));
    });
    let weak_window = window.downgrade();
    let click_ui = ui.clone();
    let click_state = state.clone();
    crate::vte_reference::click(
        window,
        move |x, y| hit(&weak_window.upgrade()?, x, y),
        move |(screen, target)| show_candidate(&click_ui, &click_state, &screen, target),
    );
    let weak_window = window.downgrade();
    crate::vte_reference::install_ctrl_hover(window, move |x, y| {
        hit(&weak_window.upgrade()?, x, y).map(|(screen, target)| {
            let label = jterm_core::review_input::safe_inline_display(
                &target.path.display().to_string(),
                160,
            );
            (screen, label)
        })
    });
    Box::new(move |path, source| {
        if state.restore.borrow().is_none() {
            *state.restore.borrow_mut() = Some((ui.capture)());
        }
        state.present_source(&ui.side_stack, ReadTarget::exact(path), source);
        ui.side_stack.set_visible(true);
        (ui.show)();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_input_requires_complete_positive_coordinates() {
        assert_eq!(parse_jump(" 42 "), Some((42, LineTarget::LineOnly)));
        for input in ["42-56", " 42 - 056 "] {
            assert_eq!(parse_jump(input), Some((42, LineTarget::ThroughLine(56))));
        }
        assert_eq!(parse_jump("1-1"), Some((1, LineTarget::ThroughLine(1))));
        for input in ["42:8", " 42 ： 08 "] {
            assert_eq!(parse_jump(input), Some((42, LineTarget::Source(8))));
        }
        for input in [
            "",
            "0",
            "-2",
            "+3",
            "1:0",
            "0:1",
            ":2",
            "1:",
            "1：:2",
            "1:2:3",
            "1:2x",
            "0-1",
            "1-0",
            "2-1",
            "1-",
            "1--2",
            "1-2-3",
            "1-2:3",
            "1:2-3",
            "1-18446744073709551616",
            "1\n2",
            "18446744073709551616",
        ] {
            assert_eq!(parse_jump(input), None, "{input:?}");
        }
        assert_eq!(
            parse_jump(&format!("1{}", " ".repeat(MAX_JUMP_BYTES))),
            None
        );
    }

    #[test]
    fn location_text_preserves_literal_paths_and_rejects_unsafe_names() {
        let path = Path::new(r"/tmp/示例 folder/a\b.rs:12:3");
        assert_eq!(
            location_text(path, 8).as_deref(),
            Some(r"/tmp/示例 folder/a\b.rs:12:3:8")
        );
        assert!(location_text(path, 0).is_none());
        for name in [
            "relative.rs",
            "/a\nb",
            "/a\tb",
            "/a\u{1b}b",
            "/a\u{202e}b",
            "/a\u{2028}b",
        ] {
            assert!(location_text(Path::new(name), 1).is_none(), "{name:?}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let non_utf8 = std::ffi::OsStr::from_bytes(b"/a\xffb");
            assert!(location_text(Path::new(non_utf8), 1).is_none());
        }
    }

    #[test]
    fn conversation_links_keep_terminal_confirmation_and_path_guards() {
        let path = candidate("/tmp/report.png", true).expect("explicit local reference");
        assert!(ReadTarget::terminal(path, None).is_terminal_reference());
        for raw in [
            "../secret.png",
            "$HOME/key.txt",
            "https://example.test/a.png",
            "a\nb.png",
        ] {
            assert!(candidate(raw, true).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn candidates_are_not_remote_uris_or_relative_cwd_guesses() {
        let candidate = |raw| super::candidate(raw, false);
        for name in ["Read Me.md:3:2", "O'Brien.rs:2:3"] {
            assert!(candidate(name).is_none());
            assert_eq!(super::candidate(name, true), Some(PathBuf::from(name)));
        }
        for value in [
            "$HOME.md",
            "../file.md",
            "https://example.test/a.md",
            "a\nb.md",
        ] {
            assert!(super::candidate(value, true).is_none(), "{value:?}");
        }
        for name in ["README.md", "package.json", "App.tsx:12:3"] {
            assert_eq!(
                candidate(name),
                Some(PathBuf::from(name)),
                "exact filename is preserved"
            );
        }
        for rejected in ["ordinary", "example.com", "README.md:notes", "mailto:a.md"] {
            assert!(candidate(rejected).is_none());
        }
        assert_eq!(candidate("src/App.tsx"), Some(PathBuf::from("src/App.tsx")));
        assert_eq!(candidate("./README.md"), Some(PathBuf::from("./README.md")));
        assert!(candidate("src/../secrets").is_none());
        assert!(candidate("~/notes.md").is_none());
        assert!(candidate("$HOME/src/App.tsx").is_none());
        assert!(candidate(r"C:\src/App.tsx").is_none());
        assert_eq!(
            candidate("日本語/src/App.tsx"),
            Some(PathBuf::from("日本語/src/App.tsx"))
        );
        assert_eq!(
            candidate("file:///tmp/source.tsx").unwrap(),
            PathBuf::from("/tmp/source.tsx")
        );
        assert_eq!(
            candidate("file://localhost/tmp/source%20file.md").unwrap(),
            PathBuf::from("/tmp/source file.md")
        );
        for value in [
            "file://remote/tmp/a.md",
            "https://example.com/a.md",
            "../a.md",
            "javascript:alert(1)",
            "file:///tmp/a%0ab.md",
        ] {
            assert!(candidate(value).is_none(), "{value}");
        }
    }

    fn exercise_find_selection(
        panel: &PreviewPanel,
        press: &impl Fn(Key, ModifierType) -> bool,
        compose: &impl Fn(&gtk4::Entry) -> gtk4::IMContext,
    ) {
        let buffer = panel.text.buffer();
        let ctrl = ModifierType::CONTROL_MASK;
        let plain = ModifierType::empty();
        let at = |line, offset| buffer.iter_at_line_offset(line - 1, offset).unwrap();
        let find = |start, end| {
            assert!(panel.text.grab_focus());
            buffer.select_range(&end, &start);
            assert!(press(Key::f, ctrl));
        };

        panel.match_case.set_active(false);
        panel.whole_word.set_active(true);
        find(at(1397, 7), at(1397, 10));
        assert_eq!(panel.find_query.text(), "cat");
        assert_eq!(panel.find_query.selection_bounds(), Some((0, 3)));
        assert_eq!(panel.find_count.text(), "Match 2 of 3");
        assert_eq!(panel.selected_line(), Some(1397));
        assert!(panel.selected_location().unwrap().ends_with(":1397:8"));
        assert!(at(1397, 7).has_tag(&panel.active_match_tag));
        let alt = ModifierType::ALT_MASK;
        assert!(!press(Key::w, ctrl));
        assert!(!press(Key::Home, plain));
        assert!(!press(Key::End, ctrl | ModifierType::SHIFT_MASK));
        assert!(press(Key::a, alt));
        assert_eq!(panel.find_count.text(), "Match 2 of 2");
        assert!(press(Key::w, alt));
        assert_eq!(panel.find_count.text(), "Match 2 of 3");
        assert!(press(Key::End, ctrl));
        assert!(panel.selected_location().unwrap().ends_with(":1397:16"));
        assert!(press(Key::w, alt));
        assert_eq!(panel.find_count.text(), "2 matches");
        assert!(panel.selected_location().unwrap().ends_with(":1397"));
        assert!(press(Key::a, alt));
        assert!(press(Key::Home, ctrl));
        assert_eq!(panel.find_count.text(), "Match 1 of 3");
        assert!(press(Key::g, ctrl));
        assert!(!press(Key::w, alt));
        assert!(!press(Key::End, ctrl));
        panel.line.set_text("1397:7");
        panel.line.emit_activate();
        assert!(press(Key::F3, plain));
        assert!(panel.selected_location().unwrap().ends_with(":1397:8"));
        panel.jump_to(1397, LineTarget::LineOnly, false);
        assert_eq!(panel.find_count.text(), "3 matches");
        assert!(press(Key::F3, ModifierType::SHIFT_MASK));
        assert!(panel.selected_location().unwrap().ends_with(":1397:12"));
        assert!(press(Key::F3, ModifierType::SHIFT_MASK));
        assert!(press(Key::F3, plain));
        assert_eq!(panel.find_count.text(), "Match 3 of 3");
        assert!(panel.selected_location().unwrap().ends_with(":1397:12"));
        assert!(at(1397, 11).has_tag(&panel.active_match_tag));

        // A repeat in the query field and a source with no selection both
        // preserve the current match. A new selection repositions the same query.
        assert!(press(Key::f, ctrl));
        find(at(1397, 0), at(1397, 0));
        assert_eq!(panel.find_count.text(), "Match 3 of 3");
        let pending = compose(&panel.find_query);
        find(at(1397, 3), at(1397, 6));
        assert!(pending.preedit_string().0.is_empty());
        assert_eq!(panel.find_query.text(), "cat");
        assert_eq!(panel.find_count.text(), "Match 1 of 3");
        find(at(1397, 15), at(1397, 18)); // part of "catalog"
        assert_eq!(panel.find_count.text(), "3 matches");
        assert!(panel.selected_location().unwrap().ends_with(":1397"));
        assert!(!at(1397, 3).has_tag(&panel.active_match_tag));

        panel.whole_word.set_active(false);
        // The second displayed escape on this line represents one source
        // character. Searching backwards from it must include its interior.
        panel.find_query.set_text("202");
        panel.jump_to(1399, LineTarget::Source(11), false);
        assert!(press(Key::F3, ModifierType::SHIFT_MASK));
        assert!(panel.selected_location().unwrap().ends_with(":1399:11"));
        assert!(press(Key::F3, ModifierType::SHIFT_MASK));
        assert!(panel.selected_location().unwrap().ends_with(":1399:9"));
        find(at(1396, 0), at(1396, 256));
        assert_eq!(panel.find_query.text(), "é".repeat(256));
        assert_eq!(panel.find_count.text(), "Match 1 of 1");
        for (start, end) in [(at(1396, 0), at(1396, 257)), (at(1396, 255), at(1397, 0))] {
            panel.find_query.set_text("cat");
            find(start, end);
            assert!(panel.find_query.text().is_empty());
            assert!(panel.find_count.is_visible());
            assert_eq!(panel.find_count.text(), FIND_LIMIT_HINT);
            assert!(!panel.find_next.is_sensitive() && !panel.find_previous.is_sensitive());
            assert!(press(Key::F3, plain));
            assert_eq!(panel.selected_line(), Some(1396));
        }
        for invalid in ["é".repeat(258), "cat\nCAT".to_string()] {
            panel.find_query.set_text(&invalid);
            assert_eq!(panel.find_count.text(), FIND_LIMIT_HINT);
            assert!(panel.matches.borrow().is_empty());
        }
        panel.find_query.set_text("cat");
        assert_eq!(panel.find_count.text(), "4 matches");
        assert!(press(Key::Escape, plain));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn mapped_preview_jumps_reloads_and_retires_the_page() {
        fn check_copy(button: &gtk4::Button, expected: Option<&str>) {
            let clipboard = button.clipboard();
            clipboard.set_text("untouched");
            assert_eq!(button.is_sensitive(), expected.is_some());
            button.emit_clicked();
            let copied = gtk4::glib::MainContext::default()
                .block_on(clipboard.read_text_future())
                .unwrap()
                .unwrap();
            assert_eq!(copied.as_str(), expected.unwrap_or("untouched"));
        }

        gtk4::init().expect("GTK display");
        let fixture =
            std::env::temp_dir().join(format!("sidebar-preview-mapped-{}", std::process::id()));
        std::fs::create_dir(&fixture).unwrap();
        let path = fixture.join("source.rs");
        let source = (1..=1600)
            .map(|line| match line {
                1393 | 1394 => "\n".to_owned(),
                1396 => format!("{}\n", "é".repeat(257)),
                1397 => "中🙂 cat cat CAT catalog\n".to_owned(),
                1398 => format!("中🙂\t\u{1b}{}Z\n", "x".repeat(600)),
                1399 => "row 1399\u{2028}a\u{2029}inline\n".to_owned(),
                1600 => format!("row 1600 {} ROW 1600\n", "x".repeat(220)),
                _ => format!("row {line}\n"),
            })
            .collect::<String>();
        std::fs::write(&path, &source).unwrap();

        let stack = gtk4::Stack::new();
        stack.add_named(&gtk4::Label::new(Some("Files")), Some("files"));
        let state = Rc::new(PreviewState::default());
        state.observe_stack(&stack);
        let window = gtk4::Window::builder()
            .child(&stack)
            .default_width(280)
            .default_height(410)
            .build();
        window.present();
        let wait = |stage: &str, condition: &dyn Fn() -> bool| {
            for _ in 0..400 {
                while gtk4::glib::MainContext::default().iteration(false) {}
                if condition() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("preview did not settle during {stage}");
        };

        let reference = fixture.join("source.rs:1400:3");
        state.present_source(&stack, ReadTarget::terminal(reference.clone(), None), None);
        let panel = state.current.borrow().as_ref().unwrap().clone();
        let controllers = panel.root.observe_controllers();
        let keys = (0..controllers.n_items())
            .find_map(|i| {
                controllers
                    .item(i)
                    .and_downcast::<gtk4::EventControllerKey>()
            })
            .unwrap();
        let press = |key: Key, mods: ModifierType| {
            keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &mods])
        };
        let ctrl = ModifierType::CONTROL_MASK;
        let shift = ModifierType::SHIFT_MASK;
        let alt = ModifierType::ALT_MASK;
        let plain = ModifierType::empty();
        assert!(panel.approval.is_visible() && !panel.loading.get());
        assert!(!panel.open_default.is_sensitive());
        assert!(!panel.reload.is_sensitive());
        assert!(panel.target.borrow().as_ref().unwrap().path.is_absolute());
        assert!(!press(Key::r, ctrl));
        assert!(!press(Key::c, alt));
        assert!(!press(Key::l, alt));
        panel.reload.emit_clicked();
        panel.read();
        assert!(!panel.loading.get() && !panel.loaded.get() && panel.approval.is_visible());
        check_copy(&panel.copy_location, None);
        panel.confirm.emit_clicked();
        let target_visible = || {
            let Some(scroll) = panel.text.vadjustment() else {
                return false;
            };
            let Some(iter) = panel.text.buffer().iter_at_line(1399) else {
                return false;
            };
            let (y, height) = panel.text.line_yrange(&iter);
            panel.loaded.get()
                && scroll.value() > 1000.0
                && f64::from(y) >= scroll.value()
                && f64::from(y + height) <= scroll.value() + scroll.page_size()
        };
        wait("source navigation", &target_visible);
        assert_eq!(panel.line.text(), "1400");
        let digits = panel.gutter.buffer().iter_at_line_offset(1399, 3).unwrap();
        let last_digit = panel.gutter.iter_location(&digits);
        assert!(last_digit.x() + last_digit.width() <= panel.gutter.visible_rect().width());
        assert_eq!(panel.selected_source_lines().unwrap().as_str(), "row 1400");
        let buffer = panel.text.buffer();
        let (start, end) = buffer.bounds();
        assert!(buffer
            .text(&start, &end, true)
            .contains("row 1399\\u{2028}a\\u{2029}inline"));
        assert_eq!(buffer.line_count(), 1601);
        assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
        assert!(panel.status.text().contains("column 3 (reported)"));
        assert_eq!(panel.seek.get(), Some((1400, LineTarget::Reported(3))));
        assert!(panel.selected_location().unwrap().ends_with(":1400"));
        assert_eq!(panel.target.borrow().as_ref().unwrap().path, path);
        let bounds = panel.copy_location.compute_bounds(&window).unwrap();
        assert_eq!(window.width(), 280);
        assert!(panel.copy_location.is_mapped() && bounds.width() > 0.0);
        assert!(bounds.x() >= 0.0 && bounds.x() + bounds.width() <= 280.0);
        check_copy(&panel.copy_line, Some("row 1400"));
        panel.copy_line.clipboard().set_text("untouched");
        assert!(gtk4::prelude::WidgetExt::activate(&panel.copy_line));
        panel.jump_to(1401, LineTarget::LineOnly, false);
        let copied = gtk4::glib::MainContext::default()
            .block_on(panel.copy_line.clipboard().read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(copied.as_str(), "row 1400");
        panel.jump_to(1400, LineTarget::LineOnly, false);
        let resolved = format!("{}:1400", path.display());
        check_copy(&panel.copy_location, Some(&resolved));

        // A range supersedes the terminal's reported line, even if the
        // drag runs backwards. The clipboard captures the key-down target.
        assert!(panel.text.grab_focus());
        let pos = |line, offset| buffer.iter_at_line_offset(line - 1, offset).unwrap();
        buffer.select_range(&pos(1397, 2), &pos(1393, 0));
        assert_eq!(panel.copy_line.label().as_deref(), Some("Copy lines"));
        assert!(panel
            .copy_line
            .tooltip_text()
            .unwrap()
            .contains("1393–1397"));
        assert!(!press(Key::l, alt | ctrl));
        assert!(!press(Key::L, alt | shift));
        assert!(press(Key::l, alt));
        assert_eq!(panel.copy_line.label().as_deref(), Some("Copied ✓"));
        let clipboard = panel.copy_line.clipboard();
        let copied = gtk4::glib::MainContext::default()
            .block_on(clipboard.read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(
            copied,
            format!(
                "\n\nrow 1395\n{}\n中🙂 cat cat CAT catalog",
                "é".repeat(257)
            )
        );
        assert!(buffer.has_selection());
        assert_eq!(panel.copy_location.label().as_deref(), Some("Copy range"));
        assert!(panel
            .copy_location
            .tooltip_text()
            .unwrap()
            .contains("1393-1397"));
        assert!(press(Key::c, alt));
        assert_eq!(panel.copy_line.label().as_deref(), Some("Copy lines"));
        assert!(!panel.copy_line.has_css_class("local-preview-copied"));
        buffer.select_range(&pos(1393, 0), &pos(1395, 0));
        let clipboard = panel.copy_location.clipboard();
        let copied = gtk4::glib::MainContext::default()
            .block_on(clipboard.read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(copied, format!("{}:1393-1397", path.display()));
        // Both selected rows are empty. The first character of 1395 was
        // not selected. Reversing direction must keep the same interval.
        for reverse in [true, false] {
            let (a, b) = if reverse { (1395, 1393) } else { (1393, 1395) };
            buffer.select_range(&pos(a, 0), &pos(b, 0));
            check_copy(&panel.copy_line, Some("\n"));
            check_copy(
                &panel.copy_location,
                Some(&format!("{}:1393-1394", path.display())),
            );
        }
        buffer.select_range(&pos(1393, 0), &pos(1394, 0));
        assert_eq!(panel.copy_line.label().as_deref(), Some("Copy line"));
        check_copy(&panel.copy_line, Some(""));
        check_copy(
            &panel.copy_location,
            Some(&format!("{}:1393", path.display())),
        );
        buffer.place_cursor(&pos(1394, 0));
        assert_eq!(
            panel.copy_location.label().as_deref(),
            Some("Copy location")
        );
        check_copy(&panel.copy_location, Some(&resolved));

        // Exercise the delegate's actual IM context: a synthetic preedit
        // signal alone cannot detect a commit surviving reload or unmap.
        let surface = window.surface().unwrap();
        let display = surface.display();
        let keyboard = display.default_seat().unwrap().keyboard().unwrap();
        let input = |im: &gtk4::IMContext, key, mods| {
            let code = display.map_keyval(key).unwrap()[0];
            for down in [true, false] {
                im.filter_key(
                    down,
                    &surface,
                    &keyboard,
                    0,
                    code.keycode(),
                    mods,
                    code.group(),
                );
            }
        };
        let compose = |entry: &gtk4::Entry| {
            assert!(entry.grab_focus());
            entry.set_position(-1);
            let text = entry.delegate().and_downcast::<gtk4::Text>().unwrap();
            let controllers = text.observe_controllers();
            let im = (0..controllers.n_items())
                .find_map(|i| {
                    controllers
                        .item(i)
                        .and_downcast::<gtk4::EventControllerKey>()?
                        .im_context()
                })
                .unwrap();
            if let Some(multi) = im.downcast_ref::<gtk4::IMMulticontext>() {
                multi.set_context_id(Some("gtk-im-context-simple"));
            }
            for key in [Key::u, Key::_3, Key::_1] {
                input(&im, key, ctrl | shift);
            }
            assert!(composing(&window) && !im.preedit_string().0.is_empty());
            im
        };

        for key in [Key::F, Key::G, Key::R] {
            assert!(!press(key, ctrl | shift));
        }
        assert!(!panel.loading.get() && !panel.find.is_active());
        assert!(press(Key::f, ctrl));
        panel.find_query.set_text("row 160");
        assert_eq!(panel.find_count.text(), "2 matches");
        for mods in [ctrl, ModifierType::ALT_MASK, ctrl | shift] {
            assert!(!press(Key::F3, mods));
        }
        let query_im = compose(&panel.find_query);
        let other = gtk4::Window::new();
        assert!(!composing(&other));
        other.destroy();
        for (key, mods) in [
            (Key::F3, plain),
            (Key::Home, ctrl),
            (Key::End, ctrl),
            (Key::a, alt),
            (Key::w, alt),
            (Key::F3, shift),
            (Key::f, ctrl),
            (Key::c, alt),
            (Key::l, alt),
            (Key::g, ctrl),
            (Key::r, ctrl),
            (Key::Return, plain),
            (Key::KP_Enter, shift),
            (Key::Escape, plain),
        ] {
            assert!(!press(key, mods));
        }
        panel.find_query.emit_activate();
        panel.find_next.emit_clicked();
        assert_eq!(panel.selected_line(), Some(1400));
        assert!(!panel.loading.get() && panel.find.is_active());
        input(&query_im, Key::Escape, plain);
        assert!(!composing(&window));
        assert_eq!(panel.find_query.text(), "row 160");

        assert!(press(Key::g, ctrl));
        assert!(panel
            .line
            .delegate()
            .and_downcast::<gtk4::Text>()
            .unwrap()
            .is_focus());
        panel.line.set_text("2");
        let line_im = compose(&panel.line);
        panel.line.emit_activate();
        assert!(!press(Key::Escape, plain));
        input(&line_im, Key::Return, plain);
        assert!(!composing(&window));
        assert_eq!(panel.line.text(), "21");
        assert_eq!(panel.selected_line(), Some(1400));
        let line_im = compose(&panel.line);
        panel.find_query.grab_focus();
        assert!(line_im.preedit_string().0.is_empty());
        let query_im = compose(&panel.find_query);
        panel.find.set_active(false);
        assert!(query_im.preedit_string().0.is_empty());
        assert!(press(Key::f, ctrl));
        panel.match_case.set_active(false);
        assert_eq!(panel.find_count.text(), "3 matches");
        assert!(press(Key::F3, plain));
        assert_eq!(panel.selected_line(), Some(1600));
        panel.find_next.emit_clicked();
        assert_eq!(panel.selected_line(), Some(1600));
        assert_eq!(panel.find_count.text(), "Match 3 of 3");
        wait("horizontal match reveal", &|| {
            panel.text.hadjustment().unwrap().value() > 100.0
        });
        assert!(panel.selected_source_lines().unwrap().ends_with("ROW 1600"));
        let hit = panel.matches.borrow().active().unwrap();
        assert!(panel
            .text
            .buffer()
            .iter_at_line_index(1599, hit.start as i32)
            .unwrap()
            .has_tag(&panel.active_match_tag));
        panel.find_next.emit_clicked();
        assert_eq!(panel.selected_line(), Some(160));
        check_copy(
            &panel.copy_location,
            Some(&format!("{}:160:1", path.display())),
        );
        buffer.select_range(&pos(1397, 1), &pos(1398, 2));
        check_copy(
            &panel.copy_line,
            Some(&format!(
                "中🙂 cat cat CAT catalog\n中🙂\t\\u{{1b}}{}Z",
                "x".repeat(600)
            )),
        );
        check_copy(
            &panel.copy_location,
            Some(&format!("{}:1397-1398", path.display())),
        );
        assert!(press(Key::F3, shift));
        assert!(!buffer.has_selection());
        assert_eq!(panel.copy_line.label().as_deref(), Some("Copy line"));
        assert!(panel.selected_location().unwrap().contains(":1600:"));
        assert_eq!(panel.find_count.text(), "Match 3 of 3");
        assert!(press(Key::KP_Enter, shift));
        assert_eq!(panel.find_count.text(), "Match 2 of 3");
        panel.find_previous.emit_clicked();
        assert_eq!(panel.selected_line(), Some(160));
        assert!(press(Key::Escape, plain));
        assert!(!panel.find.is_active() && panel.text.is_focus());
        assert!(panel.selected_location().unwrap().ends_with(":160"));
        exercise_find_selection(&panel, &press, &compose);

        let jump = |input: &str| {
            panel.line.set_text(input);
            panel.line.emit_activate();
        };
        assert!(press(Key::g, ctrl));
        jump("1398：4");
        assert_eq!(panel.line.text(), "1398:4");
        let at = |byte| buffer.iter_at_line_index(1397, byte).unwrap();
        let start = "中🙂\t".len() as i32;
        let end = start + "\\u{1b}".len() as i32;
        assert!(at(start).has_tag(&panel.column_tag));
        assert!(at(end - 1).has_tag(&panel.column_tag));
        assert!(!at(end).has_tag(&panel.column_tag));
        let precise = format!("{}:1398:4", path.display());
        check_copy(&panel.copy_location, Some(&precise));
        let clipboard = panel.copy_location.clipboard();
        clipboard.set_text("untouched");
        assert!(!press(Key::c, ctrl));
        assert!(!press(Key::C, ctrl | shift));
        assert!(press(Key::c, alt));
        jump("1398:605");
        let copied = gtk4::glib::MainContext::default()
            .block_on(clipboard.read_text_future())
            .unwrap()
            .unwrap();
        assert_eq!(copied.as_str(), precise);
        let last = at(end + 600);
        assert!(last.has_tag(&panel.column_tag));
        assert!(!at(start).has_tag(&panel.column_tag));
        let visible = || {
            let rect = panel.text.iter_location(&last);
            let view = panel.text.visible_rect();
            rect.x() >= view.x()
                && rect.x() + rect.width() <= view.x() + view.width()
                && rect.y() >= view.y()
                && rect.y() + rect.height() <= view.y() + view.height()
        };
        wait("horizontal column reveal", &visible);
        assert!(panel.text.hadjustment().unwrap().value() > 100.0);
        panel.wrap_toggle.set_active(true);
        jump("1398:605");
        wait("wrapped column reveal", &|| {
            visible() && panel.text.line_yrange(&last).0 < panel.text.visible_rect().y()
        });
        panel.wrap_toggle.set_active(false);
        jump("1398:606");
        assert!(panel.status.text().contains("1–605"));
        assert!(!last.has_tag(&panel.column_tag));
        jump("1601:1");
        assert!(panel.status.text().contains("empty"));
        for invalid in ["0", "1:2x", &format!("1{}x", " ".repeat(MAX_JUMP_BYTES))] {
            jump("1400");
            assert_eq!(panel.selected_line(), Some(1400));
            jump(invalid);
            assert_eq!(panel.selected_line(), None);
            assert!(!panel.copy_line.is_sensitive() && !panel.copy_location.is_sensitive());
        }
        check_copy(&panel.copy_location, None);
        assert!(!press(Key::c, alt));
        assert!(!press(Key::l, alt));
        check_copy(&panel.copy_line, None);
        // An explicit highlight is optional for a manual source selection.
        buffer.select_range(&pos(1599, 0), &buffer.end_iter());
        check_copy(
            &panel.copy_line,
            Some(&format!("row 1599\nrow 1600 {} ROW 1600", "x".repeat(220))),
        );
        check_copy(
            &panel.copy_location,
            Some(&format!("{}:1599-1600", path.display())),
        );
        buffer.select_range(&pos(1599, 0), &pos(1599, 1));
        check_copy(&panel.copy_line, Some("row 1599"));
        check_copy(
            &panel.copy_location,
            Some(&format!("{}:1599", path.display())),
        );
        buffer.place_cursor(&pos(1599, 1));
        check_copy(&panel.copy_line, None);
        check_copy(&panel.copy_location, None);
        panel.jump_to(1400, LineTarget::Reported(3), true);
        wait("source navigation after find", &target_visible);

        std::fs::write(&reference, "literal colon filename").unwrap();
        std::fs::remove_file(&path).unwrap();
        let line_im = compose(&panel.line);
        panel.reload.emit_clicked();
        assert!(line_im.preedit_string().0.is_empty());
        assert!(panel.loaded.get() && panel.body.is_visible());
        assert_eq!(panel.text.buffer().line_count(), 1601);
        wait("failed reload", &|| !panel.loading.get());
        assert!(panel
            .read_status
            .text()
            .contains("Showing the last preview"));
        assert_eq!(panel.text.buffer().line_count(), 1601);
        check_copy(&panel.copy_location, Some(&resolved));
        std::fs::write(&path, format!("{source}updated\n")).unwrap();
        buffer.select_range(&pos(1397, 0), &pos(1399, 1));
        check_copy(
            &panel.copy_location,
            Some(&format!("{}:1397-1399", path.display())),
        );
        assert!(press(Key::r, ctrl));
        wait("source reload", &|| {
            !panel.loading.get() && target_visible()
        });
        assert_eq!(panel.target.borrow().as_ref().unwrap().path, path);
        assert_eq!(panel.text.buffer().line_count(), 1602);
        assert!(!panel.text.buffer().has_selection());
        check_copy(&panel.copy_line, Some("row 1400"));
        check_copy(&panel.copy_location, Some(&resolved));
        std::fs::write(&path, "shortened").unwrap();
        panel.reload.emit_clicked();
        wait("shortened source", &|| !panel.loading.get());
        assert!(panel.status.text().contains("outside this file"));
        check_copy(&panel.copy_location, None);
        panel.line.set_text("1");
        panel.line.emit_activate();
        check_copy(&panel.copy_location, Some(&format!("{}:1", path.display())));
        check_copy(&panel.copy_text, Some("shortened"));
        check_copy(&panel.copy_path, path.to_str());

        let line_im = compose(&panel.line);
        state.present_source(&stack, ReadTarget::exact(reference.clone()), None);
        assert!(line_im.preedit_string().0.is_empty() && !composing(&window));
        let exact = state.current.borrow().as_ref().unwrap().clone();
        wait("exact filename read", &|| exact.loaded.get());
        assert_eq!(exact.text.buffer().line_count(), 1);
        assert_eq!(exact.seek.get(), None);
        assert!(!panel.active.get());
        check_copy(&panel.copy_path, None);
        check_copy(&panel.copy_text, None);
        check_copy(&panel.copy_line, None);
        check_copy(&panel.copy_location, None);
        check_copy(&exact.copy_location, None);
        exact.jump_to(1, LineTarget::LineOnly, false);
        check_copy(
            &exact.copy_location,
            Some(&format!("{}:1", reference.display())),
        );

        // Identical visible text, different source columns after reload.
        std::fs::write(&reference, "\\u{1b}X").unwrap();
        exact.reload.emit_clicked();
        wait("literal escape", &|| !exact.loading.get());
        exact.line.set_text("1:2");
        exact.line.emit_activate();
        let tagged = |byte| {
            exact
                .text
                .buffer()
                .iter_at_line_index(0, byte)
                .unwrap()
                .has_tag(&exact.column_tag)
        };
        assert!(tagged(1) && !tagged(6));
        std::fs::write(&reference, "\u{1b}X").unwrap();
        exact.reload.emit_clicked();
        wait("escaped control", &|| !exact.loading.get());
        assert!(!tagged(1) && tagged(6));
        let line = format!("{}:1", reference.display());
        check_copy(&exact.copy_location, Some(&format!("{line}:2")));

        // The active Find hit stays at byte 6 but its source column changes.
        exact.find.set_active(true);
        exact.find_query.set_text("X");
        exact.find_step(false);
        check_copy(&exact.copy_location, Some(&format!("{line}:2")));
        std::fs::write(&reference, "\\u{1b}X").unwrap();
        exact.reload.emit_clicked();
        wait("find in literal escape", &|| !exact.loading.get());
        check_copy(&exact.copy_location, Some(&format!("{line}:7")));
        exact.jump_to(1, LineTarget::LineOnly, false);
        check_copy(&exact.copy_location, Some(&line));
        exact.find_step(false);
        std::fs::write(&reference, "new text").unwrap();
        exact.reload.emit_clicked();
        wait("removed match", &|| !exact.loading.get());
        check_copy(&exact.copy_location, Some(&line));
        check_copy(&exact.copy_line, Some("new text"));

        // A range keeps literal-first approval. Neither selecting nor reloading
        // a shorter file may leave a stale range available for copying.
        let range_file = fixture.join("range-test.rs");
        std::fs::write(&range_file, "before\r\nfirst\r\n\r\nlast\r\nafter").unwrap();
        let range_ref = fixture.join("range-test.rs:2-4");
        let target = ReadTarget::terminal(range_ref.clone(), None);
        assert!(target.confirmation_target().contains("lines 2–4"));
        let range = state.present_source(&stack, target, None);
        assert!(!range.loaded.get() && !range.loading.get());
        range.confirm.emit_clicked();
        wait("range approval", &|| range.loaded.get());
        assert_eq!(range.line.text(), "2-4");
        let highlighted = |index| {
            range
                .text
                .buffer()
                .iter_at_line(index)
                .unwrap()
                .has_tag(&range.highlight)
        };
        assert!(
            !highlighted(0)
                && highlighted(1)
                && highlighted(2)
                && highlighted(3)
                && !highlighted(4)
        );
        check_copy(&range.copy_line, Some("first\n\nlast"));
        check_copy(&range.copy_location, range_ref.to_str());
        let range_buffer = range.text.buffer();
        range_buffer.select_range(
            &range_buffer.iter_at_line(4).unwrap(),
            &range_buffer.end_iter(),
        );
        let final_line = format!("{}:5", range_file.display());
        check_copy(&range.copy_line, Some("after"));
        check_copy(&range.copy_location, Some(&final_line));
        range.reload.emit_clicked();
        wait("unchanged range reload", &|| !range.loading.get());
        assert!(range_buffer.has_selection());
        check_copy(&range.copy_line, Some("after"));
        check_copy(&range.copy_location, Some(&final_line));
        range.line.set_text("4-5");
        range.line.emit_activate();
        assert!(!range_buffer.has_selection());
        assert!(!highlighted(2) && highlighted(3) && highlighted(4));
        check_copy(&range.copy_line, Some("last\nafter"));
        check_copy(
            &range.copy_location,
            Some(&format!("{}:4-5", range_file.display())),
        );
        std::fs::write(&range_ref, "literal").unwrap();
        std::fs::write(&range_file, "before\nfirst\n\nlast").unwrap();
        range.reload.emit_clicked();
        wait("out of bounds range after reload", &|| !range.loading.get());
        assert!(range.status.text().contains("outside this file"));
        assert!(!highlighted(3));
        check_copy(&range.copy_line, None);
        check_copy(&range.copy_location, None);
        check_copy(&range.copy_path, range_file.to_str());

        let unsafe_name = fixture.join("unsafe\nname.md");
        std::fs::write(&unsafe_name, "# Example").unwrap();
        let markdown = state.present_source(&stack, ReadTarget::exact(unsafe_name.clone()), None);
        wait("Markdown source", &|| markdown.loaded.get());
        markdown.jump_to(1, LineTarget::LineOnly, false);
        assert!(!markdown.filename.text().contains('\n'));
        check_copy(&markdown.copy_line, Some("# Example"));
        check_copy(&markdown.copy_location, None);
        markdown.find.set_active(true);
        markdown.find_query.set_text("Example");
        markdown.markdown_toggle.set_active(true);
        assert!(!markdown.copy_location.is_visible() && !markdown.copy_line.is_visible());
        std::fs::write(&unsafe_name, "# Title\nExampleExample").unwrap();
        markdown.reload.emit_clicked();
        wait("rendered reload", &|| !markdown.loading.get());
        markdown.markdown_toggle.set_active(false);
        assert_eq!(markdown.find_count.text(), "2 matches");
        let unsafe_buffer = markdown.text.buffer();
        unsafe_buffer.select_range(&unsafe_buffer.start_iter(), &unsafe_buffer.end_iter());
        check_copy(&markdown.copy_location, None);
        check_copy(&markdown.copy_line, Some("# Title\nExampleExample"));
        markdown.find_step(false);
        let second = markdown.text.buffer().iter_at_line_index(1, 7).unwrap();
        assert!(second.has_tag(&markdown.match_tag));
        assert!(!second.has_tag(&markdown.active_match_tag));
        markdown.find_step(false);
        assert!(second.has_tag(&markdown.active_match_tag));

        let prompt =
            state.present_source(&stack, ReadTarget::terminal("source.rs".into(), None), None);
        prompt.directory.set_text(fixture.to_str().unwrap());
        let directory_im = compose(&prompt.directory);
        prompt.prepare.emit_clicked();
        assert!(prompt.target.borrow().is_none() && !prompt.confirm.is_sensitive());
        input(&directory_im, Key::Escape, plain);
        prompt.prepare.emit_clicked();
        assert!(prompt.confirm.is_sensitive());
        prompt.read();
        assert!(!prompt.loading.get() && prompt.approval.is_visible());

        let image_path = fixture.join("sample.png");
        image::RgbaImage::from_pixel(640, 480, image::Rgba([24, 80, 130, 255]))
            .save(&image_path)
            .unwrap();
        state.present_source(&stack, ReadTarget::exact(image_path), None);
        let image = state.current.borrow().as_ref().unwrap().clone();
        wait("image read and allocation", &|| {
            image.loaded.get() && image.image_scroll.width() > 0
        });
        assert_eq!(window.width(), 280);
        assert!(!image.copy_location.is_visible());
        assert_eq!(image.status.text(), "640 × 480 pixels");
        assert_eq!(
            image.image_scroll.hscrollbar_policy(),
            gtk4::PolicyType::Never
        );
        image.zoom.set_selected(1);
        let expected_width = (160.0 / f64::from(image.picture.scale_factor())).round() as i32;
        assert_eq!(
            image.picture.paintable().unwrap().intrinsic_width(),
            expected_width
        );
        image.zoom.set_selected(7);
        wait("image zoom", &|| {
            let scroll = image.image_scroll.hadjustment();
            scroll.upper() > scroll.page_size() + 100.0
        });
        assert_eq!(window.width(), 280);
        let axes = image.image_axes();
        let check_center = |center: [f64; 2]| {
            for (scroll, fraction) in axes.iter().zip(center) {
                let expected = fraction * scroll.upper() - scroll.page_size() / 2.0;
                assert!(
                    (scroll.value() - expected).abs() <= 1.0,
                    "expected {expected}, found {} at zoom {}",
                    scroll.value(),
                    image.zoom.selected()
                );
            }
        };
        check_center([0.5, 0.5]);
        for (scroll, fraction) in axes.iter().zip([0.35, 0.65]) {
            scroll.set_value(scroll.upper() * fraction - scroll.page_size() / 2.0);
        }
        let width = axes[0].upper();
        image.zoom.set_selected(8);
        wait("zoom around a panned region", &|| {
            axes[0].upper() == width * 2.0
        });
        check_center([0.35, 0.65]);
        image.reload.emit_clicked();
        wait("image reload", &|| !image.loading.get());
        check_center([0.35, 0.65]);
        // A burst of zoom commands can arrive within a single frame.
        image.zoom.set_selected(6);
        image.zoom.set_selected(7);
        wait("zoom back", &|| axes[0].upper() == width);
        check_center([0.35, 0.65]);
        image.zoom.set_selected(0);
        wait("fit after zoom", &|| {
            axes.iter().all(|axis| axis.value() == 0.0)
        });
        assert_eq!(window.width(), 280);
        state.close(&stack);
        assert!(!image.active.get());
        assert_eq!(stack.visible_child_name().as_deref(), Some("files"));
        assert!(stack.child_by_name(PAGE).is_none());

        let csv = fixture.join("sample.csv");
        std::fs::write(&csv, "item,count\nApple,3").unwrap();
        let doc = state.present_source(
            &stack,
            ReadTarget {
                path: csv,
                mode: ReadMode::Codex,
            },
            None,
        );
        wait("verified Codex file", &|| {
            doc.loaded.get() && doc.open_default.is_mapped()
        });
        assert!(doc.open_default.is_sensitive());
        assert!(!doc.approval.is_visible());
        assert!(!doc.page_controls.is_visible());
        doc.update_page_controls(0, 2);
        wait("page buttons", &|| doc.next_page.is_mapped());
        let alt = gtk4::gdk::ModifierType::ALT_MASK;
        assert!(!doc.page_shortcut(
            gtk4::gdk::Key::Page_Down,
            alt | gtk4::gdk::ModifierType::SHIFT_MASK
        ));
        assert!(doc.page_shortcut(gtk4::gdk::Key::Page_Up, alt));
        assert!(!doc.loading.get());
        let ctrl = gtk4::gdk::ModifierType::CONTROL_MASK;
        assert!(!doc.page_shortcut(gtk4::gdk::Key::j, ctrl | alt));
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        assert!(doc.editing_page());
        assert_eq!(doc.page_number.selection_bounds(), Some((0, 1)));
        doc.page_number.set_text("0");
        doc.page_number.emit_activate();
        assert!(doc.page_number.has_css_class("error"));
        doc.page_number.set_text("1");
        assert!(!doc.page_number.has_css_class("error"));
        assert!(!doc.loading.get());
        assert!(doc.next_page.grab_focus());
        doc.update_page_controls(1, 2);
        assert!(doc.previous_page.is_focus());
        doc.update_page_controls(0, 2);
        assert!(doc.next_page.is_focus());
        assert!(doc.open_default.grab_focus());
        doc.update_page_controls(1, 2);
        assert!(doc.open_default.is_focus());
        assert!(doc.previous_page.grab_focus());
        doc.update_page_controls(0, 1);
        assert!(doc.reload.is_focus());
        doc.read();
        assert!(doc.close.is_focus());
        wait("reload after shrink", &|| !doc.loading.get());
        assert!(doc.close.is_focus());
        assert!(doc.open_default.grab_focus());
        doc.read();
        assert!(doc.close.is_focus());
        assert!(doc.copy_path.grab_focus());
        wait("reload with focus moved", &|| !doc.loading.get());
        assert!(doc.copy_path.is_focus());
        assert!(!doc.page_shortcut(gtk4::gdk::Key::End, alt));
        assert!(!doc.page_shortcut(gtk4::gdk::Key::j, ctrl));

        // Start the first read again without pumping GTK between the
        // keystrokes. Enter must never activate the focused Close button.
        std::fs::write(
            fixture.join("sample.csv"),
            "item,count\n".to_owned() + &"Apple,3\n".repeat(401),
        )
        .unwrap();
        doc.loaded.set(false);
        doc.close.grab_focus();
        doc.read();
        assert!(doc.loading.get());
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        assert!(doc.editing_page());
        doc.page_number.set_text("2");
        doc.page_number.emit_activate();
        assert!(doc.submit_on_load.get());
        doc.page_number.set_text("3");
        assert!(!doc.submit_on_load.get());
        doc.page_number.emit_activate();
        assert!(doc.close.grab_focus());
        assert!(!doc.submit_on_load.get());
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        doc.page_number.set_text("3");
        doc.page_number.emit_activate();
        wait("jump requested before loading", &|| {
            !doc.loading.get() && doc.page.get() == 2
        });
        assert_eq!(doc.page_number.text().as_str(), "3");
        assert_eq!(window.width(), 280);

        // Do not pump the main loop between gestures. The second request
        // must move relative to the pending destination, not the screen.
        assert_eq!(doc.page_count.get(), 3);
        assert!(doc.close.grab_focus());
        assert!(doc.page_shortcut(gtk4::gdk::Key::Page_Up, alt));
        doc.previous_page.emit_clicked();
        assert_eq!(doc.page.get(), 2);
        assert_eq!(doc.navigation_page(), 0);
        assert!(!doc.previous_page.is_sensitive());
        wait("two rapid previous pages", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 0);
        assert!(doc.requested_page.get().is_none());

        // A jump back to the visible page cancels queued forward movement.
        // Keep a new, unsubmitted draft intact while the read completes.
        doc.next_page.emit_clicked();
        assert!(doc.page_shortcut(gtk4::gdk::Key::End, alt));
        assert_eq!(doc.navigation_page(), 2);
        assert!(doc.page_shortcut(gtk4::gdk::Key::j, ctrl));
        doc.page_number.set_text("1");
        doc.page_number.emit_activate();
        assert_eq!(doc.navigation_page(), 0);
        doc.page_number.set_text("2");
        wait("reverse page jump", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 0);
        assert_eq!(doc.page_number.text().as_str(), "2");
        doc.page_number.emit_activate();
        wait("submit preserved draft", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 1);

        // A failed read cannot commit a queued page or replay it on retry.
        assert!(doc.close.grab_focus());
        let csv = fixture.join("sample.csv");
        std::fs::remove_file(&csv).unwrap();
        assert!(doc.page_shortcut(gtk4::gdk::Key::Home, alt));
        assert!(doc.page_shortcut(gtk4::gdk::Key::End, alt));
        wait("missing document", &|| !doc.loading.get());
        assert_eq!(doc.page.get(), 1);
        assert!(doc.requested_page.get().is_none());
        assert!(doc.next_page.is_sensitive() && doc.previous_page.is_sensitive());
        assert_eq!(doc.page_number.text().as_str(), "2");
        std::fs::write(&csv, "item,count\nNew,1\n").unwrap();
        doc.read();
        assert!(doc.page_shortcut(gtk4::gdk::Key::End, alt));
        wait("shrink during navigation", &|| !doc.loading.get());
        assert_eq!((doc.page.get(), doc.page_count.get()), (0, 1));
        assert!(!doc.page_controls.is_visible());
        assert!(doc.requested_page.get().is_none());

        // A CBZ can switch from a searchable listing to a picture.
        let cbz = |page, content| PreviewSnapshot {
            preview: LoadedPreview {
                path: fixture.join("book.cbz"),
                location: None,
                content,
            },
            label: "CBZ".into(),
            page,
            pages: 2,
        };
        let listing = local_preview_file::source_text(b"cover.png".to_vec()).unwrap();
        doc.finish(Ok(cbz(1, PreviewContent::Text(listing))));
        doc.find.set_active(true);
        doc.find_query.set_text("cover");
        assert!(doc.find_query.grab_focus());
        doc.finish(Ok(cbz(0, read_exact(&fixture.join("sample.png")).unwrap())));
        assert!(doc.owns_focus() && doc.close.is_focus());
        assert!(!doc.find.is_active() && !doc.find_tools.is_visible());
        assert_eq!(doc.find_query.text(), "cover");

        state.close(&stack);
        assert!(!doc.active.get());
        window.close();
        std::fs::remove_dir_all(fixture).unwrap();
    }
}
