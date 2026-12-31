use super::{DynamicColors, OwnedPty, SelectionFeedHold, SubmissionSurface};
use crate::{config::Config, shared_terminal::SharedTerminal};
use gtk::prelude::*;
use jterm_gtk_view::{
    EmbeddedTerminal, FindFrame, FindMatch, FindRegion, FindSnapshot, HistoryAnchor,
    KittyScreenRouting, PaneEvent, Pty, PtyExit, TerminalOutput, TerminalProfile, TranscriptAnchor,
    TranscriptView,
};
use relm4::gtk;
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
};

type Input = Box<dyn Fn(&[u8]) -> Result<(), String>>;

pub(super) struct SharedActiveTerminal {
    #[cfg(target_os = "linux")]
    pub(super) phone: Rc<crate::terminal_remote_gtk::Recent>,
    terminal: Rc<EmbeddedTerminal<Transport>>,
    shell_paper: Rc<Cell<Option<gtk::gdk::RGBA>>>,
    margin_style: Option<gtk::CssProvider>,
    output: Rc<ActiveTerminalOutput>,
    transcript: Option<TranscriptView<Transport>>,
    output_start: Cell<Option<TranscriptAnchor>>,
    pub(super) widget: gtk::Widget,
    space_layout: gtk::pango::Layout,
    #[cfg(target_os = "linux")]
    pub(super) codex_grid: Rc<crate::codex_preview_gtk::Grid>,
    input: Rc<OnceCell<InputBinding>>,
}

pub(super) struct ActiveTerminalOutput {
    runtime: TerminalOutput<Transport>,
    kitty: KittyScreenRouting,
}

impl ActiveTerminalOutput {
    pub(super) fn apply(&self, bytes: &[u8]) {
        if let Err(error) = self.runtime.apply(bytes) {
            log::warn!("Could not process active terminal output: {error}");
        }
    }

    pub(super) fn apply_kitty_screen(&self, payload: &[u8], alternate: bool) -> bool {
        self.kitty
            .forward(payload, alternate, |bytes| self.apply(bytes))
    }

    pub(super) fn finish(&self, status: PtyExit) {
        self.runtime.finish(status);
    }

    pub(super) fn reset_prompt(&self, preserve_scrollback: bool) {
        self.kitty.reset();
        if preserve_scrollback {
            self.apply(b"\x1b[0m");
            self.apply(super::MOUSE_AND_FOCUS_REPORTING_OFF);
        } else {
            self.apply(b"\x1bc");
        }
    }
}

pub(super) struct Transport {
    pty: Rc<OwnedPty>,
    input: Rc<OnceCell<InputBinding>>,
}

struct InputBinding {
    write: Input,
    hold: Rc<SelectionFeedHold>,
}

impl Pty for Transport {
    fn foreground_is_codex(&self) -> bool {
        self.pty.foreground_is_codex()
    }

    #[cfg(target_os = "linux")]
    fn foreground_uses_inline_history(&self, mouse_reporting: bool) -> bool {
        self.foreground_is_codex()
            || crate::immersive_command::foreground_inline_cli(self.pty.pid_i32())
                .is_some_and(|agent| agent.owns_inline_history(mouse_reporting))
    }

    fn before_input(&self) {
        if let Some(input) = self.input.get() {
            input.hold.flush_now();
        }
    }

    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        if super::classify_terminal_report(bytes, false).is_some() {
            return self.write_reply(bytes);
        }
        let input = self.input.get().ok_or("terminal input is not connected")?;
        (input.write)(bytes)
    }

    fn write_reply(&self, bytes: &[u8]) -> Result<(), String> {
        self.pty
            .write_protocol_reply(bytes)
            .map_err(|error| error.to_string())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.resize_with_pixels(cols, rows, None)
    }

    fn resize_with_pixels(
        &self,
        cols: u16,
        rows: u16,
        pixels: Option<(u16, u16)>,
    ) -> Result<(), String> {
        self.pty
            .try_resize_with_pixels(cols, rows, pixels.unwrap_or_default())
            .map_err(|error| error.to_string())
    }

    fn stop(&self) {
        self.pty.kill();
    }

    fn start_reader(
        &self,
        _output: impl FnMut(Vec<u8>) + 'static,
        _exit: impl FnOnce(PtyExit) + 'static,
    ) -> Result<(), String> {
        Err("the pane's existing reader owns PTY output".into())
    }
}

fn active_shell_paper(config: &Config) -> Option<gtk::gdk::RGBA> {
    config
        .workspace_wallpaper
        .then(|| crate::block_view::WallpaperLayer::shell_background(config.background, true))
}

// The Block/Chat screen moves between the dock and the transcript. Unlike
// Unified, its margins cannot be cut out of the stationary workspace scene.
// Paint behind the screen, so OSC 11 still covers the entire viewport.
fn style_margins(style: &gtk::CssProvider, screen: &gtk::TextView, config: &Config) {
    if !config.workspace_wallpaper {
        style.load_from_string("");
        return;
    }
    let paper = config.background;
    style.load_from_string(&format!(
        "overlay {{ box-shadow: inset {}px 0 {paper}, inset {}px 0 {paper}, \
                    inset 0 {}px {paper}, inset 0 {}px {paper}; }}",
        screen.left_margin(),
        -screen.right_margin(),
        screen.top_margin(),
        -screen.bottom_margin(),
    ));
}

/// Scrolling output normally leaves the cursor on the last live row. Use
/// the engine's grid, since GTK may already be proposing a different size.
/// An anchor includes scrollback and is unavailable on the alternate screen.
fn full_primary_rows(terminal: &jterm_engine::terminal::Terminal) -> Option<usize> {
    let rows = terminal.window_geometry()?.rows;
    let cursor = terminal.primary_cursor_anchor()?.row;
    let live_row = cursor.checked_sub(terminal.history_extent().end)?;
    (live_row == (rows - 1) as u64).then_some(rows)
}

fn drawn_row_count(terminal: &jterm_engine::terminal::Terminal) -> usize {
    if let Some(rows) = full_primary_rows(terminal) {
        return rows;
    }
    // Output below the cursor can still determine the live card's height.
    let Ok(frame) = terminal.frame() else {
        return 1;
    };
    let minimum = frame.cursor().row + 1;
    frame
        .rows()
        .iter()
        .enumerate()
        .skip(minimum)
        .rfind(|(_, row)| {
            row.cells
                .iter()
                .any(|cell| !cell.is_reflow_trimmable_blank())
        })
        .map_or(minimum, |(index, _)| index + 1)
}

impl SharedActiveTerminal {
    pub(super) fn new(config: &Config, pty: Rc<OwnedPty>) -> Result<Rc<Self>, String> {
        let input = Rc::new(OnceCell::new());
        let links = SharedTerminal::links();
        let runtime = TerminalOutput::new(
            Transport {
                pty,
                input: input.clone(),
            },
            80,
            24,
            TerminalProfile::Embedded,
            links.admit,
        )?;
        // Block and Chat retain the same live surface when a TUI enters its
        // alternate screen. Its default paper must reveal the workspace too.
        let theme = SharedTerminal::shell_theme(config);
        let shell_paper = Rc::new(Cell::new(active_shell_paper(config)));
        let (widget, terminal) = EmbeddedTerminal::attach(
            runtime.handle(),
            theme.clone(),
            |message, _| message.to_owned(),
            links,
        )?;
        let screen = terminal.pane().screen();
        let margin_style = if config.terminal_mode.is_unified() {
            None
        } else {
            screen
                .ancestor(gtk::Overlay::static_type())
                .map(|viewport| {
                    let style = gtk::CssProvider::new();
                    style_margins(&style, screen, config);
                    #[allow(deprecated)]
                    viewport
                        .style_context()
                        .add_provider(&style, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
                    style
                })
        };
        let paper = Rc::clone(&shell_paper);
        terminal
            .pane()
            .screen()
            .buffer()
            .tag_table()
            .connect_tag_added(move |_, tag| {
                // Explicit opaque ANSI colors and named Find/selection tags keep
                // their backgrounds. Only the repeated translucent default goes.
                if tag.name().is_none()
                    && tag.is_background_set()
                    && paper
                        .get()
                        .is_some_and(|expected| tag.background_rgba() == Some(expected))
                {
                    tag.set_background_rgba(None);
                }
            });
        terminal
            .pane()
            .set_history_row_limit(config.terminal_scrollback_lines as usize);
        terminal.enable_transcript_sources();
        #[cfg(target_os = "linux")]
        let phone =
            crate::terminal_remote_gtk::embedded(crate::terminal_remote::App::Anvil, &terminal);
        #[cfg(target_os = "linux")]
        terminal.install_inline_paging(&widget, super::ime_gate::blocked);
        terminal
            .pane()
            .screen()
            .update_property(&[gtk::accessible::Property::Description(
                "Shared active terminal",
            )]);
        let space_layout = terminal.pane().screen().create_pango_layout(Some(" "));
        space_layout.set_font_description(Some(&theme.font));
        let transcript = config
            .terminal_mode
            .is_unified()
            .then(|| TranscriptView::new(terminal.clone()));
        Ok(Rc::new(Self {
            #[cfg(target_os = "linux")]
            codex_grid: crate::codex_preview_gtk::Grid::attach(&terminal, &space_layout),
            #[cfg(target_os = "linux")]
            phone,
            terminal,
            shell_paper,
            margin_style,
            output: Rc::new(ActiveTerminalOutput {
                runtime,
                kitty: KittyScreenRouting::default(),
            }),
            transcript,
            output_start: Cell::new(None),
            widget,
            space_layout,
            input,
        }))
    }

    pub(super) fn transcript(&self) -> Option<&TranscriptView<Transport>> {
        self.transcript.as_ref()
    }

    pub(super) fn begin_output(&self) {
        self.output_start.set(
            self.terminal
                .inspect(|terminal| terminal.transcript_cursor()),
        );
    }

    pub(super) fn reset_output(&self) {
        self.output_start.set(None);
    }

    /// Read the published grid, retaining grapheme heads and soft wraps.
    /// Return whether the primary command archive belongs to this screen.
    pub(super) fn scan_quick_select(&self, picker: &mut crate::quick_select::QuickSelect) -> bool {
        self.terminal.inspect(|terminal| {
            if terminal.publication_held() {
                picker.mark_limited();
                return false;
            }
            let Ok(frame) = terminal.frame() else {
                picker.mark_limited();
                return false;
            };
            let primary = !terminal.alternate_screen_active();
            let clipped = primary
                && terminal.history_rows() > 0
                && terminal
                    .history_page(0, 1)
                    .map_or(true, |page| page.row(0).is_none_or(|row| row.wrapped));
            picker.scan_cell_frame(&frame, clipped);
            primary
        })
    }

    pub(super) fn find_snapshot(
        &self,
        screen_only: bool,
        byte_limit: usize,
        expired: &mut dyn FnMut() -> bool,
    ) -> Option<FindSnapshot> {
        let region = if screen_only {
            FindRegion::Screen
        } else if self.transcript.is_some() {
            FindRegion::Transcript
        } else {
            self.output_start
                .get()
                .map_or(FindRegion::Screen, FindRegion::CommandOutput)
        };
        self.terminal.find_snapshot(region, byte_limit, expired)
    }

    pub(super) fn find_is_current(&self, frame: &FindFrame) -> bool {
        self.terminal.find_is_current(frame)
    }

    pub(super) fn show_find(
        &self,
        frame: &FindFrame,
        hits: Rc<[FindMatch]>,
        occurrence: usize,
    ) -> bool {
        self.terminal.show_find(frame, hits, occurrence)
    }

    pub(super) fn highlight_find(&self, frame: &FindFrame, hits: Rc<[FindMatch]>) {
        self.terminal.highlight_find(frame, hits, None);
    }

    pub(super) fn repaint_find(
        &self,
        frame: &FindFrame,
        hits: Rc<[FindMatch]>,
        current: Option<usize>,
    ) -> bool {
        self.terminal.highlight_find(frame, hits, current)
    }

    pub(super) fn clear_find(&self) {
        self.terminal.clear_find();
    }

    pub(super) fn bind_input(&self, write: Input, hold: Rc<SelectionFeedHold>) {
        assert!(self.input.set(InputBinding { write, hold }).is_ok());
    }

    pub(super) fn screen(&self) -> &gtk::TextView {
        self.terminal.pane().screen()
    }

    pub(super) fn scrollback(&self) -> &gtk::Adjustment {
        self.terminal.scrollback_adjustment()
    }

    pub(super) fn embedded(&self) -> &Rc<EmbeddedTerminal<Transport>> {
        &self.terminal
    }

    pub(super) fn output_colors(&self) -> DynamicColors {
        let rgba = |(red, green, blue)| {
            gtk::gdk::RGBA::new(
                f32::from(red) / 255.0,
                f32::from(green) / 255.0,
                f32::from(blue) / 255.0,
                1.0,
            )
        };
        self.terminal.inspect(|terminal| {
            let Some((_, colors)) = terminal.paint_colors() else {
                return DynamicColors::default();
            };
            DynamicColors {
                foreground: colors.foreground_override().map(rgba),
                background: colors.background_override().map(rgba),
                cursor: None,
            }
        })
    }

    pub(super) fn output(&self) -> &Rc<ActiveTerminalOutput> {
        &self.output
    }

    #[cfg(test)]
    pub(super) fn feed(&self, bytes: &[u8]) {
        self.output.apply(bytes);
    }

    pub(super) fn on_event(&self, handler: impl Fn(PaneEvent) + 'static) {
        assert!(self.terminal.pane().set_event_handler(handler));
    }

    pub(super) fn grid_size(&self) -> (u16, u16) {
        self.terminal.pane().grid_size()
    }

    pub(super) fn has_published_grid(&self, grid: (u16, u16)) -> bool {
        self.grid_size() == grid
            && self.terminal.inspect(|terminal| {
                terminal.frame().is_ok_and(|frame| {
                    (frame.cols(), frame.rows().len()) == (usize::from(grid.0), usize::from(grid.1))
                })
            })
    }

    pub(super) fn fit_grid(&self, width: i32, height: i32) -> (u16, u16) {
        let (columns, rows) = self.terminal.fit_grid(width, height);
        let (_, _, cell_width, _) = self.cell_metrics();
        let screen = self.screen();
        // The embedded grid uses integer cell metrics, while GTK advances
        // through a rendered row using Pango's fractional font width. GTK
        // also leaves a pixel for the native caret after the last glyph.
        let available = (width - screen.left_margin() - screen.right_margin() - 1).max(0);
        let advance = f64::from(self.space_layout.size().0) / f64::from(gtk::pango::SCALE);
        let painted_columns = (f64::from(available) / advance.max(f64::from(cell_width))) as u16;
        (columns.min(painted_columns.max(1)), rows)
    }

    pub(super) fn cell_metrics(&self) -> (i32, i32, i32, i32) {
        self.terminal.pane().cell_metrics()
    }

    pub(super) fn rendered_rows_height(&self, rows: i64) -> i32 {
        let screen = self.screen();
        let Some(last) = screen.buffer().iter_at_line((rows - 1) as i32) else {
            return 0;
        };
        let (y, height) = screen.line_yrange(&last);
        // During reflow GTK can report the end of the entire buffer as y
        // for an unmeasured row. Keep the cell-based height until it settles.
        if height <= 0 {
            return 0;
        }
        y + height + screen.top_margin() + screen.bottom_margin()
    }

    pub(super) fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.terminal.resize(cols, rows)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn set_codex_grid(&self, active: bool) {
        self.codex_grid
            .set_active(self.screen(), &self.space_layout, active);
    }

    pub(super) fn update_theme(&self, config: &Config, scale: f64) {
        self.shell_paper.set(active_shell_paper(config));
        if let Some(style) = &self.margin_style {
            style_margins(style, self.screen(), config);
        }
        let theme = SharedTerminal::shell_theme_at_scale(config, scale);
        self.space_layout.set_font_description(Some(&theme.font));
        self.terminal.pane().set_theme(theme);
        #[cfg(target_os = "linux")]
        self.codex_grid.refresh(self.screen(), &self.space_layout);
        self.set_history_row_limit(config.terminal_scrollback_lines as usize);
    }

    pub(super) fn set_history_row_limit(&self, rows: usize) {
        self.terminal.pane().set_history_row_limit(rows);
    }

    pub(super) fn drawn_rows(&self) -> i64 {
        self.terminal.inspect(drawn_row_count) as i64
    }

    pub(super) fn capture(&self, start: (i64, i64), end: (i64, i64)) -> Option<String> {
        let point = |(column, row): (i64, i64)| {
            Some(HistoryAnchor {
                row: row.try_into().ok()?,
                column: column.try_into().ok()?,
            })
        };
        let (start, end) = (point(start)?, point(end)?);
        self.terminal
            .inspect(|terminal| terminal.primary_text_range(start, end).ok())
    }

    pub(super) fn kitty_cursor(&self) -> Option<(i64, i64)> {
        self.terminal.inline_image_cursor()
    }

    pub(super) fn prepare_inline_image(
        &self,
        texture: gtk::gdk::Texture,
        encoded_source_bytes: usize,
        requested: super::kitty_graphics::DisplayPlacement,
    ) -> Option<jterm_gtk_view::PendingInlineImage> {
        requested.geometry_valid.then_some(())?;
        self.terminal.prepare_inline_image(
            texture,
            encoded_source_bytes,
            jterm_gtk_view::InlineImageRequest {
                columns: requested.columns,
                rows: requested.rows?,
                move_cursor: requested.cursor_moves?,
                cursor: (requested.cursor_col, requested.cursor_row),
            },
        )
    }

    pub(super) fn admit_inline_image(&self, pending: jterm_gtk_view::PendingInlineImage) -> bool {
        self.terminal.admit_inline_image(pending)
    }

    /// Return the recent primary-screen capture and the number of live rows
    /// through the cursor. The grid height may include blank rows below it.
    pub(super) fn codex_snapshot(&self) -> Option<(String, usize)> {
        let columns = self.grid_size().0.min(2048);
        self.terminal.inspect(|terminal| {
            let cursor = terminal.primary_cursor_anchor()?;
            if cursor.row == 0 || columns == 0 {
                return None;
            }
            let history = terminal.history_extent();
            let visible_rows = usize::try_from(cursor.row.checked_sub(history.end)?).ok()? + 1;
            let start = crate::codex_presentation::capture_start(cursor.row.try_into().ok()?);
            let text = terminal
                .primary_text_range(
                    HistoryAnchor {
                        row: history.start.max(start as u64),
                        column: 0,
                    },
                    HistoryAnchor {
                        row: cursor.row,
                        column: columns,
                    },
                )
                .ok()?;
            Some((text, visible_rows))
        })
    }

    pub(super) fn cursor(&self) -> Option<(i64, i64)> {
        self.terminal.inspect(|terminal| {
            let anchor = terminal.primary_cursor_anchor()?;
            Some((i64::from(anchor.column), anchor.row.try_into().ok()?))
        })
    }
}

impl SubmissionSurface for SharedActiveTerminal {
    fn cursor_position(&self) -> (i64, i64) {
        self.cursor().unwrap_or((-1, -1))
    }

    fn row_count(&self) -> i64 {
        i64::from(self.grid_size().1)
    }

    fn prompt_anchor(&self, provisional: (i64, i64), _recorded_rows: i64) -> (i64, i64) {
        provisional
    }

    fn visible_editor_text(&self, anchor: (i64, i64)) -> Option<String> {
        self.capture(anchor, self.cursor()?)
    }

    fn suffix_is_empty(&self) -> Option<bool> {
        self.terminal
            .inspect(|terminal| terminal.primary_suffix_is_empty())
    }
}

/// The block parser admits OSC 7 as a single ST-terminated packet. Its
/// boundary remains intact during coalescing.
pub(super) fn directory_uri(bytes: &[u8]) -> Option<&str> {
    let payload = bytes.strip_prefix(b"\x1b]7;")?.strip_suffix(b"\x1b\\")?;
    std::str::from_utf8(payload).ok()
}

#[test]
fn drawn_rows_follow_scrollback_resize_and_alternate_screen() {
    use jterm_engine::native_window_ops::NativeWindowPixels;
    let pixels = NativeWindowPixels::Cell {
        width: 8,
        height: 16,
    };
    let mut terminal = jterm_engine::terminal::Terminal::new(6, 16).unwrap();
    terminal.enable_grapheme_clusters();
    terminal.set_history_row_limit(8);
    terminal
        .feed("编译 1️⃣ 👩🏽‍💻 e\u{301}\r\n".repeat(64).as_bytes())
        .unwrap();
    assert!(terminal.history_extent().start > 0);
    assert_eq!(full_primary_rows(&terminal), None);
    assert_eq!(drawn_row_count(&terminal), 6);
    terminal.set_window_pixels(6, 16, pixels).unwrap();
    assert_eq!(full_primary_rows(&terminal), Some(6));
    terminal
        .resize_with_window_pixels(8, 16, Some(pixels), || Ok(()))
        .unwrap();
    terminal.feed(b"\x1b[8;1H0123456789abcdef").unwrap();
    assert_eq!(full_primary_rows(&terminal), Some(8));
    terminal.feed(b"\x1b[?1049h\x1b[8;1H").unwrap();
    assert_eq!(full_primary_rows(&terminal), None);
    assert_eq!(drawn_row_count(&terminal), 8);
    terminal.feed(b"\x1b[?1049l\x1b[1;1H").unwrap();
    assert_eq!(full_primary_rows(&terminal), None);
    assert_eq!(drawn_row_count(&terminal), 8);
}

#[test]
fn drawn_rows_match_full_scan_at_every_cursor_row() {
    for (output, last) in [
        ("", 0),
        ("ascii", 1),
        ("\x1b[3;1H中", 3),
        ("\x1b[4;1H👩🏽‍💻", 4),
        ("\x1b[5;1H\x1b[44m \x1b[0m", 5),
        ("\x1b[6;1H ", 6),
    ] {
        let mut terminal = jterm_engine::terminal::Terminal::new(6, 16).unwrap();
        terminal.enable_grapheme_clusters();
        terminal.track_printed_spaces();
        terminal
            .set_window_pixels(
                6,
                16,
                jterm_engine::native_window_ops::NativeWindowPixels::Cell {
                    width: 8,
                    height: 16,
                },
            )
            .unwrap();
        terminal.feed(output.as_bytes()).unwrap();
        for row in 1_usize..=6 {
            terminal.feed(format!("\x1b[{row};1H").as_bytes()).unwrap();
            let frame = terminal.frame().unwrap();
            let drawn = frame.rows().iter().rposition(|line| {
                line.cells
                    .iter()
                    .any(|cell| !cell.is_reflow_trimmable_blank())
            });
            let previous = 1 + drawn.unwrap_or(0).max(frame.cursor().row);
            assert_eq!(previous, row.max(last), "{output:?} at row {row}");
            assert_eq!(full_primary_rows(&terminal), (row == 6).then_some(6));
            assert_eq!(
                drawn_row_count(&terminal),
                previous,
                "{output:?} at row {row}"
            );
        }
    }
}

#[cfg(test)]
mod wallpaper_tests {
    use super::*;

    #[test]
    fn alternate_screen_paper_uses_the_workspace_opacity_in_every_mode() {
        let mut config = Config::safe_defaults();
        config.workspace_wallpaper = true;
        for mode in [
            crate::config::TerminalMode::Block,
            crate::config::TerminalMode::Chat,
            crate::config::TerminalMode::Unified,
        ] {
            config.terminal_mode = mode;
            let theme = SharedTerminal::shell_theme(&config);
            assert_eq!(Some(theme.background), active_shell_paper(&config));
            assert_eq!(theme.background.alpha(), 0.72);
            assert_eq!(theme.background.red(), config.background.red());
            assert_eq!(theme.background.green(), config.background.green());
            assert_eq!(theme.background.blue(), config.background.blue());
        }
        config.workspace_wallpaper = false;
        assert!(active_shell_paper(&config).is_none());
        assert_eq!(
            SharedTerminal::shell_theme(&config).background,
            config.background
        );
    }
}
