//! blocks — finished-block widgets (VTE-backed) and the live ActiveBlock.
use super::*;
use crate::config::Config;
use gtk::Orientation;
use jterm_core::screen_replay::{
    CapturedExecutionSource, FinishedDocument, FinishedOutputProjection,
};
use relm4::gtk;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
use vte4::Terminal;
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
use vte4::TerminalExt;

/// A compact native reveal target. The preview is display-only and ellipsized;
/// its width must never become the minimum width of a narrow split pane.
fn set_folded_summary(button: &gtk::Button, summary: &str, preview: Option<&str>) {
    let body = button
        .child()
        .and_then(|child| child.downcast::<gtk::Box>().ok());
    let body = body.unwrap_or_else(|| {
        let body = gtk::Box::new(Orientation::Vertical, 2);
        for class in ["block-output-summary-title", "block-output-preview"] {
            let label = gtk::Label::new(None);
            label.add_css_class(class);
            label.set_xalign(0.0);
            label.set_hexpand(true);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_single_line_mode(true);
            label.set_width_chars(1);
            label.set_max_width_chars(72);
            if class == "block-output-preview" {
                label.add_css_class("dim-label");
            }
            body.append(&label);
        }
        button.set_child(Some(&body));
        button.set_halign(gtk::Align::Fill);
        button.set_hexpand(true);
        body
    });
    let title = body.first_child().and_downcast::<gtk::Label>().unwrap();
    let detail = body.last_child().and_downcast::<gtk::Label>().unwrap();
    title.set_text(summary);
    if let Some(preview) = preview {
        detail.set_text(&format!("Preview: {preview}"));
        detail.set_visible(!preview.is_empty());
    }
    let accessible = if detail.get_visible() {
        format!("{summary}. {}", detail.text())
    } else {
        summary.to_string()
    };
    button.update_property(&[gtk::accessible::Property::Label(&accessible)]);
    button.set_tooltip_text(Some(
        "Show output. Preview shows the last non-empty retained line.",
    ));
}

/// Conservative per-pane estimated-memory budget for completed-block objects.
///
/// The configurable count limit is not a memory limit: a few ANSI-heavy cards
/// can otherwise retain large Strings and VTE cell grids. The newest completed
/// block is the sole exception when it cannot fit by itself.
pub(crate) const MAX_COMPLETED_BLOCK_RETAINED_BYTES: usize = 128 * 1024 * 1024;

// A finished card owns two VTEs plus its GTK widget/controller tree. These
// bases cover allocations which cannot be inferred from text lengths.
const RETAINED_BYTES_PER_VTE_BASE: usize = 128 * 1024;
const RETAINED_BYTES_PER_WIDGET_TREE_BASE: usize = 256 * 1024;
const FINISHED_BLOCK_FIXED_RETAINED_BYTES: usize =
    2 * RETAINED_BYTES_PER_VTE_BASE + RETAINED_BYTES_PER_WIDGET_TREE_BASE;

// Anvil normally owns raw ANSI output in `full_output`; a filter may add one
// displayed copy. The plain capture lives in BlockData and the lazy find cache
// may add another. VTE cells are substantially larger than their source bytes.
const RAW_OUTPUT_RETAINED_OWNERS: usize = 2;
const PLAIN_OUTPUT_RETAINED_OWNERS: usize = 2;
const VTE_RETAINED_BYTES_PER_MATERIALIZED_BYTE: usize = 32;
// GDK may retain decoded pixels and encoded/source backing simultaneously.
const IMAGE_RETAINED_OWNERS: usize = 2;
const FINISHED_OUTPUT_FILTER_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

/// Fade a card's quick-action strip without changing the header allocation.
///
/// An invisible strip must also be insensitive: `can_target(false)` only
/// removes pointer targeting, while its child buttons can still receive Tab
/// focus and activate an action from a card that is no longer active.
pub(crate) fn reveal_block_actions(action_box: &gtk::Box, revealed: bool) {
    action_box.set_opacity(if revealed { 1.0 } else { 0.0 });
    action_box.set_can_target(revealed);
    action_box.set_sensitive(revealed);
}

/// Pointer, keyboard and popover ownership all keep actions available. In
/// particular, leaving the card with the pointer must not disable a focused
/// button or close the overflow menu underneath a keyboard user.
pub(crate) fn sync_block_actions(outer: &gtk::Box, actions: &gtk::Box) {
    reveal_block_actions(
        actions,
        outer.has_css_class("block-hovered")
            || outer.has_css_class("block-selection-active")
            || actions.has_css_class("block-actions-focused")
            || actions.has_css_class("block-actions-open"),
    );
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompletedBlockRetentionPlan {
    /// Number of oldest entries to remove from every block-indexed collection.
    pub(crate) evict_prefix: usize,
    pub(crate) retained_count: usize,
    pub(crate) retained_estimated_bytes: usize,
    /// Evictions required in addition to the configured count limit.
    pub(crate) byte_budget_evictions: usize,
    /// The explicit newest-wins exception to the hard byte cap.
    pub(crate) newest_exceeds_byte_budget: bool,
}

/// Plan prefix eviction over oldest-to-newest `(block_id, estimated_bytes)`.
///
/// Scanning backwards makes newest-wins explicit and avoids summing entries
/// which the count cap will discard. Overflow is treated as over budget.
pub(crate) fn completed_block_retention_plan(
    blocks: &[(u64, usize)],
    max_blocks: usize,
    max_bytes: usize,
) -> CompletedBlockRetentionPlan {
    let Some(&(_, newest_bytes)) = blocks.last() else {
        return CompletedBlockRetentionPlan::default();
    };

    let count_limit = max_blocks.max(1);
    let count_limited_start = blocks.len().saturating_sub(count_limit);
    let mut retained_start = blocks.len() - 1;
    let mut retained_count = 1;
    let mut retained_estimated_bytes = newest_bytes;

    for index in (count_limited_start..retained_start).rev() {
        let Some(next_bytes) = retained_estimated_bytes.checked_add(blocks[index].1) else {
            break;
        };
        if next_bytes > max_bytes {
            break;
        }
        retained_start = index;
        retained_count += 1;
        retained_estimated_bytes = next_bytes;
    }

    CompletedBlockRetentionPlan {
        evict_prefix: retained_start,
        retained_count,
        retained_estimated_bytes,
        byte_budget_evictions: retained_start.saturating_sub(count_limited_start),
        newest_exceeds_byte_budget: newest_bytes > max_bytes,
    }
}

#[allow(clippy::too_many_arguments)]
fn estimated_completed_block_retained_bytes(
    prompt_bytes: usize,
    command_bytes: usize,
    command_markup_bytes: usize,
    rendered_command_bytes: usize,
    raw_output_bytes: usize,
    materialized_output_bytes: usize,
    plain_output_bytes: usize,
    cwd_bytes: usize,
    image_pixel_bytes: usize,
) -> usize {
    FINISHED_BLOCK_FIXED_RETAINED_BYTES
        .saturating_add(raw_output_bytes.saturating_mul(RAW_OUTPUT_RETAINED_OWNERS))
        .saturating_add(plain_output_bytes.saturating_mul(PLAIN_OUTPUT_RETAINED_OWNERS))
        .saturating_add(
            materialized_output_bytes
                .min(MAX_FINISHED_VTE_GRID_CELLS)
                .saturating_mul(VTE_RETAINED_BYTES_PER_MATERIALIZED_BYTE),
        )
        // BlockData.cmd plus FinishedBlock.cmd_text.
        .saturating_add(command_bytes.saturating_mul(2))
        .saturating_add(rendered_command_bytes)
        .saturating_add(
            rendered_command_bytes
                .min(MAX_FINISHED_VTE_GRID_CELLS)
                .saturating_mul(VTE_RETAINED_BYTES_PER_MATERIALIZED_BYTE),
        )
        // BlockData.prompt plus FinishedBlock.prompt_text.
        .saturating_add(prompt_bytes.saturating_mul(2))
        .saturating_add(command_markup_bytes)
        // BlockData.cwd plus its rendered chip.
        .saturating_add(cwd_bytes.saturating_mul(2))
        .saturating_add(image_pixel_bytes.saturating_mul(IMAGE_RETAINED_OWNERS))
        .saturating_add(std::mem::size_of::<BlockData>())
        .saturating_add(std::mem::size_of::<FinishedBlock>())
}

/// Upper-bound terminal grid units from a UTF-8/control stream without parsing
/// it twice. Tabs receive a full-row allowance because tab stops are mutable.
fn terminal_grid_units_upper_bound(bytes: &[u8], cols: usize) -> usize {
    let tab_extra = cols.max(1).saturating_sub(1);
    bytes.iter().fold(bytes.len(), |units, byte| {
        if *byte == b'\t' {
            units.saturating_add(tab_extra)
        } else {
            units
        }
    })
}

fn rendered_command_bytes(cmd: &str, cmd_ansi: Option<&str>) -> Vec<u8> {
    match cmd_ansi {
        Some(ansi) if !ansi.is_empty() && !cmd.is_empty() => ansi.as_bytes().to_vec(),
        _ if cmd.is_empty() => b"(empty)".to_vec(),
        _ => highlight_command_to_ansi(cmd).into_bytes(),
    }
}

/// Conservative estimate available before a GTK/VTE widget tree exists, so
/// live finalization can evict old cards before constructing a large new one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn estimated_live_finished_block_retained_bytes(
    prompt: &str,
    cmd: &str,
    cmd_ansi: Option<&str>,
    raw_output: &str,
    plain_output_bytes: usize,
    cwd: Option<&str>,
    cols: i64,
    images: &[gtk::gdk::Texture],
) -> usize {
    let cols = cols.clamp(1, MAX_FINISHED_VTE_COLUMNS) as usize;
    let command = rendered_command_bytes(cmd, cmd_ansi);
    let materialized_output_bytes = plain_output_bytes.max(raw_output.len());
    let materialized_output_bytes = if materialized_output_bytes >= MAX_FINISHED_VTE_GRID_CELLS {
        MAX_FINISHED_VTE_GRID_CELLS
    } else {
        materialized_output_bytes.max(terminal_grid_units_upper_bound(raw_output.as_bytes(), cols))
    };
    let image_pixel_bytes = images.iter().fold(0usize, |total, texture| {
        total.saturating_add(
            (texture.width().max(0) as usize)
                .saturating_mul(texture.height().max(0) as usize)
                .saturating_mul(4),
        )
    });
    estimated_completed_block_retained_bytes(
        prompt.len(),
        cmd.len(),
        cmd_ansi.map_or(0, str::len),
        command
            .len()
            .max(terminal_grid_units_upper_bound(&command, cols)),
        raw_output.len(),
        materialized_output_bytes,
        plain_output_bytes,
        cwd.map_or(0, str::len),
        image_pixel_bytes,
    )
    .saturating_add(if images.is_empty() {
        0
    } else {
        // The pending admission ledger includes encoded backing and object
        // overhead which cannot be reconstructed from Texture dimensions.
        crate::terminal::kitty_graphics::MAX_PENDING_BYTES_PER_BLOCK
    })
}

// ─── FinishedBlock ────────────────────────────────────────────────────────────

pub(crate) const BLOCK_LIFECYCLE_SCHEMA: u32 = 0x4a54_4c32;
/// Schema before `output_head_dropped` was persisted; see `LegacyBlockDataV3`.
pub(crate) const BLOCK_LIFECYCLE_SCHEMA_V3: u32 = 0x4a54_4c31;

fn block_lifecycle_schema() -> u32 {
    BLOCK_LIFECYCLE_SCHEMA
}

/// Data for a finished command block (decoupled from widget representation)
#[derive(Clone, Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub(crate) struct BlockData {
    pub(crate) id: u64,
    pub(crate) prompt: String,
    pub(crate) cmd: String,
    pub(crate) cmd_markup: Option<String>,
    pub(crate) output: String,
    /// Status the shell reported for the command. `None` means it reported none
    /// — a distinct outcome from `Some(0)`, which older snapshots also used for
    /// "unknown". Legacy JSON exports that stored a bare number still load,
    /// since serde reads any present value as `Some`.
    pub(crate) exit_code: Option<i32>,
    #[serde(skip, default = "block_lifecycle_schema")]
    pub(crate) lifecycle_schema: u32,
    #[serde(default)]
    pub(crate) completion_provenance: CompletionProvenanceWire,
    #[serde(default)]
    pub(crate) start_mark_seen: bool,
    pub(crate) estimated_height: i32,
    pub(crate) line_count: usize,
    #[serde(default)]
    pub(crate) start_time_ms: Option<u64>,
    #[serde(default)]
    pub(crate) end_time_ms: Option<u64>,
    #[serde(default)]
    pub(crate) duration_ms: Option<u64>,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    /// Live-VTE column count at the time this block was finalized. Restored
    /// blocks render at the same cols so their byte stream (which was formatted
    /// for this width, e.g. by `ls`) reproduces the original line breaks
    /// instead of being reflowed at the current window's width. 0 = unknown
    /// (old saves before this field existed) — caller should fall back.
    #[serde(default)]
    pub(crate) cols: u16,
    /// The command line came from the shell's own OSC 133 report, not a
    /// screen scrape. Defaults to false so blocks saved before this field
    /// existed can never pose as exact evidence for agent tasks.
    #[serde(default)]
    pub(crate) command_exact: bool,
    /// The shell admitted its command report was truncated; the visible text
    /// must not be treated as the command that actually ran.
    #[serde(default)]
    pub(crate) command_truncated: bool,
    /// Capture/replay dropped earlier output; the finished card shows
    /// [`OUTPUT_HEAD_DROPPED_NOTICE`]. Defaults to false so records saved
    /// before this field exist rebuild without a notice.
    #[serde(default)]
    pub(crate) output_head_dropped: bool,
    /// Stored in the history frame extension. The archived body and JSON
    /// exports continue to carry the plain logical output.
    #[rkyv(with = rkyv::with::Skip)]
    #[serde(skip)]
    pub(crate) finished_document: Option<Arc<FinishedDocument>>,
    #[rkyv(with = rkyv::with::Skip)]
    #[serde(skip)]
    pub(crate) output_source: Option<CapturedExecutionSource>,
}

/// Fence long enough to contain `text`: untrusted output may itself hold a run
/// of backticks, and a shorter fence would end the block there. Shared with the
/// metadata record export so both record kinds fence the same way.
pub(super) fn markdown_fence(text: &str) -> String {
    let mut longest = 0usize;
    let mut current = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(longest.saturating_add(1).max(3))
}

impl BlockData {
    pub(super) fn finished_document_bytes(&self) -> usize {
        self.finished_document
            .as_deref()
            .map_or(0, FinishedDocument::retained_bytes)
    }

    pub(crate) fn is_background(&self) -> bool {
        self.cmd.trim().is_empty()
    }

    pub(crate) fn lifecycle_health(&self) -> BlockLifecycleHealth {
        assess_lifecycle(self.start_mark_seen, self.completion_provenance.into())
    }

    pub(crate) fn timing_is_authoritative(&self) -> bool {
        let completion_provenance = CompletionProvenance::from(self.completion_provenance);
        self.is_background()
            || completion_provenance == CompletionProvenance::JournalRecovered
            || (completion_provenance == CompletionProvenance::ShellReported
                && self.start_mark_seen)
    }

    pub(crate) fn lifecycle_notice(&self) -> Option<String> {
        if self.is_background() {
            return None;
        }
        match self.lifecycle_health() {
            BlockLifecycleHealth::Healthy => None,
            BlockLifecycleHealth::Recovered => Some(
                "Recovered command record — terminal rows were reconstructed from session history"
                    .to_string(),
            ),
            BlockLifecycleHealth::Degraded => Some(match self.completion_provenance.into() {
                CompletionProvenance::BoundaryInferred =>
                    "Command completion inferred from a trusted prompt boundary; exit status and timing are unavailable".to_string(),
                CompletionProvenance::ShellReported =>
                    "The shell reported an end marker without a matching command-start marker".to_string(),
                _ => "Command lifecycle provenance is degraded".to_string(),
            }),
            BlockLifecycleHealth::Incomplete => Some(
                "Command lifecycle is incomplete; no trusted completion source was retained"
                    .to_string(),
            ),
        }
    }

    /// Conservative cost of rebuilding this text-only persisted record as a
    /// finished card. A legacy zero column count uses the defensive VTE cap.
    pub(crate) fn estimated_restored_retained_bytes(&self) -> usize {
        estimated_live_finished_block_retained_bytes(
            &self.prompt,
            &self.cmd,
            self.cmd_markup.as_deref(),
            &self.output,
            self.output.len(),
            self.cwd.as_deref(),
            if self.cols == 0 {
                MAX_FINISHED_VTE_COLUMNS
            } else {
                i64::from(self.cols)
            },
            &[],
        )
        .saturating_add(self.finished_document_bytes())
    }

    /// Export block to JSON format
    pub fn to_json(&self) -> String {
        let Ok(mut value) = serde_json::to_value(self) else {
            return "{}".to_string();
        };
        if let Some(object) = value.as_object_mut() {
            if let Some(source) = &self.output_source {
                object.insert("output_source".to_string(), serde_json::json!(source));
            }
            if self.is_background() {
                object.remove("completion_provenance");
                object.remove("start_mark_seen");
            } else {
                object.insert(
                    "lifecycle_health".to_string(),
                    serde_json::Value::String(self.lifecycle_health().schema_name().to_string()),
                );
            }
            if !self.timing_is_authoritative() {
                for key in ["start_time_ms", "end_time_ms", "duration_ms"] {
                    object.insert(key.to_string(), serde_json::Value::Null);
                }
            }
        }
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string())
    }

    /// Export block to Markdown format
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();

        if self.is_background() {
            md.push_str("## Background Output\n\n");
        } else {
            md.push_str("## Command Block\n\n");

            if !self.prompt.is_empty() {
                let fence = markdown_fence(&self.prompt);
                md.push_str("**Prompt:**\n");
                md.push_str(&format!("{fence}text\n{}\n{fence}\n\n", self.prompt));
            }

            let fence = markdown_fence(&self.cmd);
            md.push_str(&format!("**Command:**\n{fence}bash\n"));
            md.push_str(&self.cmd);
            md.push_str(&format!("\n{fence}\n\n"));
        }

        if let Some(source) = &self.output_source {
            md.push_str(&format!("{source}\n\n"));
        }

        if self.output_head_dropped {
            md.push_str("Earlier output not retained.\n\n");
        }
        if !self.output.is_empty() {
            let fence = markdown_fence(&self.output);
            md.push_str(&format!("**Output:**\n{fence}\n"));
            md.push_str(&self.output);
            md.push_str(&format!("\n{fence}\n\n"));
        }

        if !self.is_background() {
            match self.exit_code {
                Some(code) => md.push_str(&format!("**Exit Code:** {code}\n\n")),
                // Do not print `0` here: an export is the copy someone reads
                // later, and "the shell never said" is the fact we have.
                None => md.push_str("**Exit Code:** not reported\n\n"),
            }
            md.push_str(&format!(
                "**Lifecycle:** {} ({})\n\n",
                self.lifecycle_health().schema_name(),
                self.completion_provenance.as_str(),
            ));
        }

        if let Some(dur) = self
            .timing_is_authoritative()
            .then_some(self.duration_ms)
            .flatten()
        {
            let dur_sec = dur as f64 / 1000.0;
            md.push_str(&format!("**Duration:** {:.3}s\n\n", dur_sec));
        }

        // Where it ran is part of what it means. A pasted block without it is
        // not reproducible, and half the commands worth exporting are
        // directory-relative.
        if let Some(cwd) = self.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
            md.push_str(&format!("**Directory:** {cwd}\n\n"));
        }

        md
    }
}

/// How a finished block's outcome is presented in its header.
///
/// [`Self::Unreported`] is its own state on purpose: a shell that emits a bare
/// `OSC 133;D` tells us a command ended and nothing about how. That used to be
/// stored as `0` and drawn as a green check with no badge, i.e. as a success
/// this terminal never observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockStatus {
    /// Output emitted while the prompt was idle: there was no command at all.
    Background,
    Succeeded,
    Failed(i32),
    /// The command was stopped by the user rather than going wrong: Ctrl+C
    /// (130), a closed pipe (141), a TERM (143), or a job-control stop
    /// (147–150, suspended — `fg` resumes it). Drawn
    /// neutral and kept out of the Failed filter and failure navigation; the
    /// raw code stays on the badge, since a script that exits 130 by itself
    /// lands here too. See [`interrupt_signal`].
    Interrupted(i32),
    Unreported,
}

/// Exit statuses that mean "this was stopped", not "this went wrong", with the
/// signal that stopped it. Painting these red floods a session with failures
/// at exactly the moments the user was in control: leaving `top`, ending a
/// `tail -f`, suspending an agent TUI with Ctrl+Z. Matches forge's
/// `BlockOutcome::interrupt_signal`.
pub(crate) fn interrupt_signal(exit_code: i32) -> Option<&'static str> {
    match jterm_core::exit_status::interrupt_signal(exit_code) {
        Some(signal) => Some(signal),
        None if jterm_core::exit_status::is_job_stop(exit_code) => {
            jterm_core::exit_status::signal_name_for_exit(exit_code)
        }
        None => None,
    }
}

/// A job-control stop leaves the job suspended, not gone, and `fg` resumes it.
/// The badge says "suspended" instead of "interrupted".
const fn is_suspension(exit_code: i32) -> bool {
    jterm_core::exit_status::is_job_stop(exit_code)
}

/// Whether a finished block counts as a failure for the Failed filter,
/// failure navigation and the scrollbar's failure ticks.
/// Badge text for a non-zero exit, the same on every surface that shows the
/// record (a Block card, Unified's zone badge, a cross-block search hit): an
/// interrupt or a stop reads "interrupted"/"suspended", anything else
/// [`super::exit_status_badge_text`].
pub(crate) fn record_exit_badge_text(code: i32) -> String {
    match interrupt_signal(code) {
        Some(_) if is_suspension(code) => format!("exit:{code} · suspended"),
        Some(_) => format!("exit:{code} · interrupted"),
        None => super::exit_status_badge_text(code),
    }
}

pub(crate) fn block_is_failure(resolved_command: &str, reported_exit_code: Option<i32>) -> bool {
    matches!(
        block_status(Some(resolved_command), reported_exit_code),
        BlockStatus::Failed(_)
    )
}

/// Translate the shared completed-block contract into anvil's renderer-owned
/// status. `resolved_command` is the final block text after OSC metadata and
/// screen-capture fallback; raw [`crate::parser::CommandMeta::command`] must not
/// be passed here on its own.
pub(crate) fn block_status(
    resolved_command: Option<&str>,
    reported_exit_code: Option<i32>,
) -> BlockStatus {
    use jterm_core::block_contract::{classify_completed, CompletedBlockOutcome};

    match classify_completed(resolved_command, reported_exit_code) {
        CompletedBlockOutcome::Background => BlockStatus::Background,
        CompletedBlockOutcome::Success => BlockStatus::Succeeded,
        CompletedBlockOutcome::Failed(code) if interrupt_signal(code).is_some() => {
            BlockStatus::Interrupted(code)
        }
        CompletedBlockOutcome::Failed(code) => BlockStatus::Failed(code),
        CompletedBlockOutcome::Unknown => BlockStatus::Unreported,
    }
}

impl BlockStatus {
    /// Left-edge stripe on the block frame.
    /// Every class [`Self::stripe_class`] can return. A recycled card shell
    /// removes all of them, so a new status can never be left out of the
    /// cleanup the way `block-interrupted` once was.
    const STRIPE_CLASSES: [&'static str; 5] = [
        "block-background",
        "block-success",
        "block-failed",
        "block-interrupted",
        "block-unknown",
    ];

    fn stripe_class(self) -> &'static str {
        match self {
            Self::Background => "block-background",
            Self::Succeeded => "block-success",
            Self::Failed(_) => "block-failed",
            Self::Interrupted(_) => "block-interrupted",
            Self::Unreported => "block-unknown",
        }
    }

    /// Header status icon, the CSS class that colours it, and its accessible
    /// name. Symbolic theme icons keep the status portable across font setups.
    fn icon(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Background => (
                "view-refresh-symbolic",
                "block-status-background",
                "Background output",
            ),
            Self::Succeeded => ("emblem-ok-symbolic", "block-status-ok", "Command succeeded"),
            Self::Failed(_) => (
                "dialog-error-symbolic",
                "block-status-bad",
                "Command failed",
            ),
            Self::Interrupted(code) if is_suspension(code) => (
                "media-playback-pause-symbolic",
                "block-status-interrupted",
                "Command suspended",
            ),
            Self::Interrupted(_) => (
                "process-stop-symbolic",
                "block-status-interrupted",
                "Command interrupted",
            ),
            Self::Unreported => (
                "dialog-question-symbolic",
                "block-status-unknown",
                "Command exit status not reported",
            ),
        }
    }

    /// Why the glyph looks the way it does. Only the state a user cannot read
    /// off a check or a cross needs explaining.
    fn icon_tooltip(self) -> Option<&'static str> {
        match self {
            Self::Unreported => Some("The shell reported no exit status for this command"),
            _ => None,
        }
    }

    /// Right-hand badge text. A status nobody reported has no number to show,
    /// so the badge is absent rather than showing a made-up one.
    fn exit_badge(self) -> Option<String> {
        match self {
            Self::Failed(code) | Self::Interrupted(code) => Some(record_exit_badge_text(code)),
            _ => None,
        }
    }

    /// Explanation for a badge whose number is `128 + signal`.
    fn exit_badge_tooltip(self) -> Option<String> {
        match self {
            Self::Failed(code) => super::exit_status_badge_tooltip(code),
            Self::Interrupted(code) => {
                let signal = interrupt_signal(code).unwrap_or("a signal");
                Some(if is_suspension(code) {
                    format!("Stopped by {signal} — resume with fg")
                } else {
                    format!("128 + signal number: stopped by {signal}, not a command failure")
                })
            }
            _ => None,
        }
    }

    /// The badge's colour: red for a failure, neutral for a stop the user
    /// asked for.
    fn exit_badge_class(self) -> &'static str {
        match self {
            Self::Interrupted(_) => "block-exit-interrupted",
            _ => "block-exit-bad",
        }
    }
}

/// Text copied for a whole block. Background blocks have no command, so copying
/// them must not introduce the blank first line that a naive `cmd + "\\n" + output`
/// join would create.
pub(crate) fn block_clipboard_text(cmd: &str, output: &str, output_only: bool) -> String {
    if output_only || cmd.trim().is_empty() {
        output.to_string()
    } else if output.trim().is_empty() {
        cmd.to_string()
    } else {
        format!("{}\n{}", cmd, output)
    }
}

/// Filters for searching/filtering blocks
#[derive(Clone, Default)]
pub struct BlockFilters {
    pub directory: Option<crate::directory_filter::DirectoryFilter>,
    pub exit_codes: Option<crate::exit_code::ExitCodes>,
    pub duration: Option<crate::duration_filter::DurationFilter>,
    pub failed_only: bool,
    pub slow_only: bool,
    pub bookmarked_only: bool,
    pub background_only: bool,
    /// Take the first matching line of each block before applying the result limit.
    pub one_per_block: bool,
    /// Visit the most recent block first, preserving line order within each block.
    pub newest_first: bool,
    pub slow_threshold_ms: u64,
    pub use_regex: bool,
}

/// Text of the dim row a finished card shows when its output lost its head.
/// Shared with forge via [`jterm_core::output_notice`].
pub(crate) const OUTPUT_HEAD_DROPPED_NOTICE: &str =
    jterm_core::output_notice::EARLIER_OUTPUT_NOT_RETAINED;

/// Tooltip for [`OUTPUT_HEAD_DROPPED_NOTICE`], from the family contract.
pub(crate) fn output_head_dropped_tooltip() -> &'static str {
    jterm_core::output_notice::output_notice_tooltip(OUTPUT_HEAD_DROPPED_NOTICE)
        .expect("OUTPUT_HEAD_DROPPED_NOTICE is a known family notice")
}

pub(crate) struct FinishedBlock {
    pub(crate) id: u64,
    /// Commandless output emitted while the shell prompt was idle.
    pub(crate) is_background: bool,
    pub(crate) widget: gtk::Box,
    /// Everything the card draws, wrapped one level below `widget` so
    /// virtualization can hide the contents while `widget` stays in the
    /// document at a pinned placeholder height. See
    /// [`FinishedBlock::set_virtualized`].
    content: gtk::Box,
    /// Last real allocation of this card, kept as the placeholder height.
    virtualized_height: Rc<Cell<i32>>,
    virtualized: Rc<Cell<bool>>,
    /// Density which [`Self::virtualized_height`] currently describes. Keeping
    /// the two together lets a live switch translate a parked placeholder
    /// without remeasuring an allocation which still has the old margins.
    compact: Rc<Cell<bool>>,
    pub(crate) prompt_text: String,
    /// Read-only VTE displaying the executed command when the card has one.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(crate) command_vte: Option<vte4::Terminal>,
    #[cfg(anvil_shared_terminal)]
    pub(crate) command_document: Option<jterm_gtk_view::FinishedTextView>,
    /// Read-only VTE displaying the captured output. Finished output takes its
    /// full natural height; scrolling belongs to the outer block canvas.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(crate) output_vte: Option<vte4::Terminal>,
    #[cfg(anvil_shared_terminal)]
    pub(crate) output_document: Option<jterm_gtk_view::FinishedOutputView>,
    #[cfg(anvil_shared_terminal)]
    output_document_height: Rc<Cell<i32>>,
    /// Visible per-block scrollbar for long output, bound to `output_vte`'s
    /// private adjustment.
    output_scrollbar: gtk::Scrollbar,
    /// Raw ANSI-bearing output bytes — the source for filter re-feed and the
    /// copy-output action. Mutable so filter can swap the displayed slice
    /// without losing the original.
    pub(crate) full_output: Rc<RefCell<String>>,
    /// Filtered output override. `None` means render `full_output` directly, so
    /// every finished block does not retain a second copy of a potentially huge
    /// log. Allocated only while a filter changes what is displayed.
    displayed_output: Rc<RefCell<Option<String>>>,
    /// Lazy-populated ANSI-stripped view of `full_output`, used as the haystack
    /// for find-within-blocks. Avoids re-stripping on every keystroke. Cleared
    /// when `full_output` is rewritten by a filter action; otherwise kept for
    /// the lifetime of the block (finished blocks are append-once in practice).
    pub(crate) stripped_output: Rc<RefCell<Option<String>>>,
    pub(crate) cmd_text: String,
    pub(crate) copy_cmd_btn: gtk::Button,
    pub(crate) copy_output_btn: gtk::Button,
    pub(crate) rerun_btn: gtk::Button,
    pub(crate) review_btn: gtk::Button,
    pub(crate) details_btn: gtk::Button,
    pub(crate) filter_btn: gtk::Button,
    pub(crate) clear_review_btn: gtk::Button,
    pub(crate) review_shelf: gtk::Box,
    pub(crate) header_row: gtk::Box,
    pub(crate) action_box: gtk::Box,
    pub(super) more_btn: gtk::Button,
    /// Visible keyboard contract for the active edge of a Block selection.
    /// It sits before the expanding spacer so showing it consumes slack rather
    /// than shifting timestamp/status metadata.
    pub(crate) selection_hint: gtk::Label,
    /// Persistent selection legend, independent of transient refusal text.
    pub(crate) selection_hint_steady: Rc<RefCell<String>>,
    /// Only the newest refusal timeout may restore the steady legend.
    pub(crate) selection_feedback_generation: Rc<Cell<u64>>,
    /// Fold or unfold this card's output, and whether it is folded now. Same
    /// exposure as `toggle_filter`, for the menu item and the keyboard action.
    pub(crate) toggle_collapsed: Rc<dyn Fn()>,
    collapsed_state: Rc<Cell<bool>>,
    /// Toggle the per-block output filter without discarding its query. Exposed
    /// so the Warp-compatible keyboard action can target the selected/latest block.
    pub(crate) toggle_filter: Rc<dyn Fn()>,
    /// Filled when the owning pane connects its actions. Archive cards
    /// have no live prompt and must not keep one alive.
    filter_prompt: Rc<glib::WeakRef<gtk::Widget>>,
    /// Explicit Warp-style navigation affordance for oversized output.
    pub(crate) jump_bottom_btn: gtk::Button,
    pub(crate) bookmark_star: gtk::Image,
    pub(crate) status_icon: gtk::Image,
    /// Header chip naming an untrusted completion; hidden on a healthy record.
    lifecycle_chip: gtk::Label,
    /// Dim "Earlier output not retained" row above the output, shown only
    /// when the capture lost its head (see [`FinishedBlock::set_output_head_dropped`]).
    output_notice: gtk::Label,
    /// Whether this card's output lost its head. Read by the collapse toggle,
    /// which hides and restores the notice with the output it describes.
    output_head_dropped: Rc<Cell<bool>>,
    /// Column count the output VTE is sized to — needed for re-feed (filter).
    pub(crate) cols: i64,
    /// Number of rows allocated to this finished output. Kept with the widget
    /// so filter re-renders use the same full-height canvas allocation.
    pub(crate) viewport_cap: i64,
    /// Current non-expanded row target, recomputed from the pane height minus
    /// the live input block height.
    dynamic_viewport_rows: Rc<Cell<i64>>,
    /// Render geometry plus filtered-text generation. A remap at the same
    /// geometry must not re-feed and transiently reset the card height.
    render_stamp: Rc<RenderStampState>,
    /// Cost cache for deriving wrapped rows from the displayed transcript.
    /// This is deliberately separate from `render_stamp`: equal row counts do
    /// not prove that VTE already contains the right bytes or geometry.
    visual_rows_cache: Rc<Cell<Option<OutputVisualRowsCacheEntry>>>,
    displayed_generation: Rc<Cell<u64>>,
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    command_bytes: Rc<Vec<u8>>,
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    command_render_cols: Rc<Cell<i64>>,
    command_base_rows: i64,
    capture_rows: i64,
    max_expanded_cap: i64,
    output_rows: i64,
    expanded: Rc<Cell<bool>>,
    pub(super) expand_btn: gtk::Button,
    /// True only when this block has more output rows than can be shown at once.
    pub(crate) output_scrollable: bool,
    /// Whether this block is tall enough to expose long-block navigation.
    pub(crate) long_output: bool,
    estimated_retained_bytes: usize,
}

impl Clone for FinishedBlock {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            is_background: self.is_background,
            widget: self.widget.clone(),
            content: self.content.clone(),
            virtualized_height: self.virtualized_height.clone(),
            virtualized: self.virtualized.clone(),
            compact: self.compact.clone(),
            prompt_text: self.prompt_text.clone(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            command_vte: self.command_vte.clone(),
            #[cfg(anvil_shared_terminal)]
            command_document: self.command_document.clone(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            output_vte: self.output_vte.clone(),
            #[cfg(anvil_shared_terminal)]
            output_document: self.output_document.clone(),
            #[cfg(anvil_shared_terminal)]
            output_document_height: self.output_document_height.clone(),
            output_scrollbar: self.output_scrollbar.clone(),
            cmd_text: self.cmd_text.clone(),
            full_output: self.full_output.clone(),
            displayed_output: self.displayed_output.clone(),
            stripped_output: self.stripped_output.clone(),
            copy_cmd_btn: self.copy_cmd_btn.clone(),
            copy_output_btn: self.copy_output_btn.clone(),
            rerun_btn: self.rerun_btn.clone(),
            review_btn: self.review_btn.clone(),
            details_btn: self.details_btn.clone(),
            filter_btn: self.filter_btn.clone(),
            clear_review_btn: self.clear_review_btn.clone(),
            review_shelf: self.review_shelf.clone(),
            header_row: self.header_row.clone(),
            action_box: self.action_box.clone(),
            more_btn: self.more_btn.clone(),
            selection_hint: self.selection_hint.clone(),
            selection_hint_steady: self.selection_hint_steady.clone(),
            selection_feedback_generation: self.selection_feedback_generation.clone(),
            toggle_collapsed: self.toggle_collapsed.clone(),
            collapsed_state: self.collapsed_state.clone(),
            toggle_filter: self.toggle_filter.clone(),
            filter_prompt: self.filter_prompt.clone(),
            jump_bottom_btn: self.jump_bottom_btn.clone(),
            bookmark_star: self.bookmark_star.clone(),
            status_icon: self.status_icon.clone(),
            lifecycle_chip: self.lifecycle_chip.clone(),
            output_notice: self.output_notice.clone(),
            output_head_dropped: self.output_head_dropped.clone(),
            cols: self.cols,
            viewport_cap: self.viewport_cap,
            dynamic_viewport_rows: self.dynamic_viewport_rows.clone(),
            render_stamp: self.render_stamp.clone(),
            visual_rows_cache: self.visual_rows_cache.clone(),
            displayed_generation: self.displayed_generation.clone(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            command_bytes: self.command_bytes.clone(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            command_render_cols: self.command_render_cols.clone(),
            command_base_rows: self.command_base_rows,
            capture_rows: self.capture_rows,
            max_expanded_cap: self.max_expanded_cap,
            output_rows: self.output_rows,
            expanded: self.expanded.clone(),
            expand_btn: self.expand_btn.clone(),
            output_scrollable: self.output_scrollable,
            long_output: self.long_output,
            estimated_retained_bytes: self.estimated_retained_bytes,
        }
    }
}

/// Lightweight shell-command syntax highlighter (Warp-style). Emits an ANSI
/// (SGR) string so it can flow through the same `set_active_output_buffer`
/// rendering path as real shell output. Best-effort, dependency-free:
///   - command name (first word, and first word after a pipe/operator): bold cyan
///   - flags (`-x`, `--long`): dim/gray
///   - quoted strings: green
///   - operators (`| & ; > <`): magenta
///   - `$VAR` references: cyan
///
/// Whitespace and all other text are emitted verbatim in the default color, so
/// the reconstructed buffer text matches the command exactly.
pub(crate) fn highlight_command_to_ansi(cmd: &str) -> String {
    const RESET: &str = "\x1b[0m";
    let mut out = String::with_capacity(cmd.len() + 32);
    let mut i = 0usize;
    let mut expect_command = true;
    while i < cmd.len() {
        let c = cmd[i..].chars().next().unwrap();
        if c.is_whitespace() {
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            let start = i;
            i += c.len_utf8();
            while i < cmd.len() {
                let ch = cmd[i..].chars().next().unwrap();
                if quote == '"' && ch == '\\' {
                    i += ch.len_utf8();
                    if i < cmd.len() {
                        let escaped = cmd[i..].chars().next().unwrap();
                        i += escaped.len_utf8();
                    }
                    continue;
                }
                let done = ch == quote;
                i += ch.len_utf8();
                if done {
                    break;
                }
            }
            out.push_str("\x1b[32m");
            out.push_str(&cmd[start..i]);
            out.push_str(RESET);
            expect_command = false;
            continue;
        }
        if matches!(c, '|' | '&' | ';' | '>' | '<') {
            let start = i;
            while i < cmd.len() {
                let ch = cmd[i..].chars().next().unwrap();
                if !matches!(ch, '|' | '&' | ';' | '>' | '<') {
                    break;
                }
                i += ch.len_utf8();
            }
            out.push_str("\x1b[35m");
            out.push_str(&cmd[start..i]);
            out.push_str(RESET);
            expect_command = true;
            continue;
        }
        let start = i;
        while i < cmd.len() {
            let cc = cmd[i..].chars().next().unwrap();
            if cc.is_whitespace() || matches!(cc, '|' | '&' | ';' | '>' | '<' | '"' | '\'') {
                break;
            }
            i += cc.len_utf8();
        }
        let word = &cmd[start..i];
        if word.starts_with('-') {
            out.push_str("\x1b[90m");
            out.push_str(word);
            out.push_str(RESET);
        } else if word.starts_with('$') {
            out.push_str("\x1b[36m");
            out.push_str(word);
            out.push_str(RESET);
        } else if expect_command {
            out.push_str("\x1b[1;36m");
            out.push_str(word);
            out.push_str(RESET);
            expect_command = false;
        } else {
            out.push_str(word);
        }
    }
    out
}

fn filter_row_key_closes(key: gtk::gdk::Key, modifiers: gtk::gdk::ModifierType) -> bool {
    use gtk::gdk::{Key, ModifierType as Mod};
    let chord = modifiers
        & (Mod::CONTROL_MASK
            | Mod::SHIFT_MASK
            | Mod::ALT_MASK
            | Mod::SUPER_MASK
            | Mod::META_MASK
            | Mod::HYPER_MASK);
    (key == Key::Escape && chord.is_empty())
        || (matches!(key, Key::f | Key::F) && chord == (Mod::ALT_MASK | Mod::SHIFT_MASK))
}

#[cfg(test)]
#[test]
fn filter_close_keys_preserve_typing_and_other_shortcuts() {
    use gtk::gdk::{Key, ModifierType as Mod};
    let chord = Mod::ALT_MASK | Mod::SHIFT_MASK;
    assert!(filter_row_key_closes(Key::Escape, Mod::empty()));
    assert!(filter_row_key_closes(Key::F, chord));
    assert!(filter_row_key_closes(Key::f, chord | Mod::LOCK_MASK));
    assert!(!filter_row_key_closes(Key::f, Mod::empty()));
    assert!(!filter_row_key_closes(Key::f, Mod::ALT_MASK));
    assert!(!filter_row_key_closes(Key::Escape, Mod::CONTROL_MASK));
    assert!(!filter_row_key_closes(Key::F, chord | Mod::SUPER_MASK));
    assert!(!filter_row_key_closes(Key::F, chord | Mod::CONTROL_MASK));
}

/// Filter raw output (ANSI preserved) to the lines matching `query`, honoring
/// regex / case / invert and `context` lines of surroundings (Warp's
/// BlockFilterQuery). `None` means the caller should borrow `full` directly;
/// this covers an empty query, an invalid regex, and a result identical to the
/// original transcript without cloning it into a temporary display override.
fn filter_output_lines(
    full: &str,
    query: &str,
    use_regex: bool,
    case_sensitive: bool,
    invert: bool,
    context: usize,
) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    let re = if use_regex {
        match regex::RegexBuilder::new(query)
            .case_insensitive(!case_sensitive)
            .build()
        {
            Ok(re) => Some(re),
            Err(_) => return None,
        }
    } else {
        None
    };
    let lines: Vec<&str> = full.lines().collect();
    let matches_line = |line: &str| -> bool {
        let hit = if let Some(ref re) = re {
            re.is_match(line)
        } else if case_sensitive {
            line.contains(query)
        } else {
            contains_case_insensitive(line.as_bytes(), query.as_bytes())
        };
        hit ^ invert
    };
    let mut keep = vec![false; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if matches_line(line) {
            let lo = i.saturating_sub(context);
            let hi = i.saturating_add(context).saturating_add(1).min(lines.len());
            for slot in keep.iter_mut().take(hi).skip(lo) {
                *slot = true;
            }
        }
    }

    // `str::lines().join("\n")` (the legacy result) normalizes CRLF and
    // removes a final LF. Only borrow `full` when joining every retained line
    // would be byte-identical; otherwise preserve those exact old semantics.
    if keep.iter().all(|kept| *kept) && !full.ends_with('\n') && !full.contains("\r\n") {
        return None;
    }

    let (kept_lines, kept_bytes) = lines
        .iter()
        .zip(&keep)
        .filter(|(_, kept)| **kept)
        .fold((0usize, 0usize), |(count, bytes), (line, _)| {
            (count.saturating_add(1), bytes.saturating_add(line.len()))
        });
    let mut filtered =
        String::with_capacity(kept_bytes.saturating_add(kept_lines.saturating_sub(1)));
    let mut wrote_line = false;
    for (line, kept) in lines.iter().zip(&keep) {
        if !kept {
            continue;
        }
        if wrote_line {
            filtered.push('\n');
        }
        filtered.push_str(line);
        wrote_line = true;
    }
    Some(filtered)
}

fn output_row_count(text: &str) -> i64 {
    let text = output_display_text(text);
    if text.is_empty() {
        1
    } else {
        let trailing_blank_row =
            text.ends_with('\n') || (text.ends_with('\r') && !text.ends_with("\r\n"));
        let rows = text.lines().count().max(1) as i64;
        if trailing_blank_row {
            rows + 1
        } else {
            rows
        }
    }
}

#[cfg(test)]
thread_local! {
    static OUTPUT_VISUAL_ROW_COUNT_CALLS: Cell<usize> = const { Cell::new(0) };
    static OUTPUT_VISUAL_ROWS_CACHE_HITS: Cell<usize> = const { Cell::new(0) };
    static OUTPUT_VISUAL_ROWS_CACHE_MISSES: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OutputVisualRowsCacheEntry {
    effective_cols: i64,
    displayed_generation: u64,
    rows: i64,
}

/// Rows occupied after VTE wraps the snapshot at `cols`. Finished cards need
/// this rather than the logical line count, otherwise a stack trace containing
/// very long type names is still pushed into the VTE's private scrollback.
pub(crate) fn output_visual_row_count(text: &str, cols: i64) -> i64 {
    output_visual_row_count_with_plain(text, None, cols)
}

pub(super) fn output_visual_row_count_with_plain(
    text: &str,
    stripped: Option<&str>,
    cols: i64,
) -> i64 {
    #[cfg(test)]
    OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));
    use unicode_width::UnicodeWidthChar;

    let cols = cols.max(1) as usize;
    // Count what the terminal leaves on screen, not the byte stream used to
    // produce it.  Programs such as apt repeatedly repaint a progress row with
    // CR + EL and wrap ordinary text in SGR/OSC sequences.  Counting those
    // control bytes (and every overwritten progress update) can turn a short
    // result into a false "long output" block.  Long blocks are fitted to the
    // pane height, so that misclassification shows up as a large blank tail.
    // `strip_ansi` applies the horizontal cursor/erase semantics as well as
    // removing escape sequences, which makes this estimate match the VTE
    // snapshot closely enough for the short/long decision.
    // `strip_ansi` must replay cursor motion and erases, but for ordinary text
    // its result is byte-for-byte identical. Borrow the common case directly
    // so a cache miss scans once without first allocating an equally large
    // String. ESC, CR, and BS are exactly the slow-path identity boundary used
    // by `strip_ansi_with_clear_detect`.
    let rendered;
    let text = if memchr::memchr3(0x1b, b'\r', b'\x08', text.as_bytes()).is_none() {
        text
    } else if let Some(stripped) = stripped {
        stripped
    } else {
        rendered = strip_ansi(text);
        rendered.as_str()
    };
    let text = output_display_text(text);
    if text.is_empty() {
        return 1;
    }

    text.split('\n')
        .map(|line| {
            let line = line.trim_end_matches('\r');
            // A glyph is at most as wide as its UTF-8 encoding here. Tabs
            // can advance farther, so they still need the column walk.
            if cols > 1 && line.len() <= cols && !line.as_bytes().contains(&b'\t') {
                return 1;
            }
            if line.len() > cols && line.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
                return line.len().div_ceil(cols) as i64;
            }

            // Preserve the existing conservative estimate for a degenerate
            // one-column grid, where a two-cell glyph cannot fit at all.
            if cols == 1 {
                let mut width = 0usize;
                for ch in line.chars() {
                    width += match ch {
                        '\t' => 8 - (width % 8),
                        _ => UnicodeWidthChar::width(ch).unwrap_or(0),
                    };
                }
                return width.max(1) as i64;
            }

            let mut rows = 1i64;
            let mut column = 0usize;
            for ch in line.chars() {
                if ch == '\t' {
                    // VTE's default tab stops are eight columns apart. HT
                    // stops at the right margin and never triggers autowrap;
                    // after a full row it leaves the pending wrap untouched.
                    // Custom tab-stop escape sequences are outside this
                    // stripped-text estimate, as are custom cursor margins.
                    if column < cols {
                        column = (column + 8 - column % 8).min(cols - 1);
                    }
                    continue;
                }
                let width = UnicodeWidthChar::width(ch).unwrap_or(0);
                if width == 0 {
                    continue;
                }
                // VTE wraps a wide glyph as a unit when only one cell remains.
                // A full last row wraps only upon the next positive-width
                // character, never a combining mark or trailing tab.
                if column + width > cols {
                    rows += 1;
                    column = 0;
                }
                column += width;
            }
            rows
        })
        .sum::<i64>()
        .max(1)
}

fn cached_output_visual_row_count(
    cache: &Cell<Option<OutputVisualRowsCacheEntry>>,
    text: &str,
    effective_cols: i64,
    displayed_generation: u64,
) -> i64 {
    if let Some(entry) = cache.get().filter(|entry| {
        entry.effective_cols == effective_cols && entry.displayed_generation == displayed_generation
    }) {
        #[cfg(test)]
        OUTPUT_VISUAL_ROWS_CACHE_HITS.with(|hits| hits.set(hits.get().saturating_add(1)));
        return entry.rows;
    }

    #[cfg(test)]
    OUTPUT_VISUAL_ROWS_CACHE_MISSES.with(|misses| misses.set(misses.get().saturating_add(1)));
    let rows = output_visual_row_count(text, effective_cols);
    cache.set(Some(OutputVisualRowsCacheEntry {
        effective_cols,
        displayed_generation,
        rows,
    }));
    rows
}

/// Start a new displayed-text generation and invalidate its derived row count.
/// Clear before wrapping so `u64::MAX -> 0` can never alias a stale generation
/// zero entry, even if a future caller advances without immediately measuring.
fn advance_displayed_generation(
    generation: &Cell<u64>,
    visual_rows_cache: &Cell<Option<OutputVisualRowsCacheEntry>>,
) -> u64 {
    visual_rows_cache.set(None);
    let next = generation.get().wrapping_add(1);
    generation.set(next);
    next
}

/// Finished VTEs follow their pixel allocation once a split becomes narrower
/// than the columns recorded with the block. Row and height math must use that
/// same width or map/refit passes alternate between two geometries.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn effective_render_cols(vte: &vte4::Terminal, recorded_cols: i64) -> i64 {
    clamp_render_cols(recorded_cols, vte.width() as i64, vte.char_width())
}

fn clamp_render_cols(recorded_cols: i64, width_px: i64, cell_width_px: i64) -> i64 {
    let recorded = recorded_cols.clamp(1, MAX_FINISHED_VTE_COLUMNS);
    if width_px <= 0 || cell_width_px <= 0 {
        return recorded;
    }
    recorded.min((width_px / cell_width_px).max(2))
}

pub(super) fn output_display_text(text: &str) -> &str {
    let text = if let Some(stripped) = text.strip_prefix("\r\n") {
        stripped
    } else if let Some(stripped) = text.strip_prefix('\n') {
        stripped
    } else if let Some(stripped) = text.strip_prefix('\r') {
        stripped
    } else {
        text
    };

    if let Some(stripped) = text.strip_suffix("\r\n") {
        stripped
    } else if let Some(stripped) = text.strip_suffix('\n') {
        stripped
    } else if let Some(stripped) = text.strip_suffix('\r') {
        stripped
    } else {
        text
    }
}

fn line_count_text(rows: i64) -> String {
    if rows == 1 {
        "1 line".to_string()
    } else {
        format!("{rows} lines")
    }
}

fn collapsed_output_summary(rows: i64, has_text: bool, images: usize) -> String {
    let mut parts = Vec::new();
    if has_text {
        parts.push(line_count_text(rows));
    }
    if images > 0 {
        parts.push(format!(
            "{images} {}",
            if images == 1 { "image" } else { "images" }
        ));
    }
    format!("▸ {} hidden — show output", parts.join(" · "))
}

/// Rows a finished block spends on chrome that is not its output: the header,
/// wrapping context, command row and the card's own padding. Reserved alongside the live input cell so a
/// capped block still leaves the prompt visible beneath it.
const FINISHED_BLOCK_NON_OUTPUT_ROWS: i64 = 4;

/// Rows of output a finished block may show, derived from the history
/// viewport's own height.
///
/// The reserve is the live input cell's *minimum* height, never its current
/// one. A cap that followed the live cell would change twice per command — the
/// cell grows to the full viewport while a command runs and collapses back at
/// the next prompt — and every change re-feeds every finished block's VTE, so
/// the whole history visibly collapsed to three rows and re-expanded on each
/// Enter. Keeping the reserve constant makes the cap a pure function of pane
/// geometry, so a command run re-fits nothing.
fn fitted_output_rows_for_viewport(
    viewport_rows: Option<i64>,
    fallback_rows: i64,
    output_rows: i64,
) -> i64 {
    let output_rows = output_rows.max(1);
    let reserve = super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS;
    viewport_rows
        .map(|rows| rows.saturating_sub(reserve))
        .unwrap_or(fallback_rows)
        .max(3)
        .min(output_rows)
}

/// [`fitted_output_rows_for_viewport`] against the pane this block actually
/// hangs in. Falls back to the caller's rows while the block has no
/// `ScrolledWindow` ancestor yet (construction, before the card is inserted).
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn fitted_output_rows_for_widget(
    vte: &vte4::Terminal,
    fallback_rows: i64,
    output_rows: i64,
) -> i64 {
    let viewport_rows = vte
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_then(|widget| widget.downcast::<gtk::ScrolledWindow>().ok())
        .and_then(|scroll| super::viewport_rows_for(vte, &scroll));
    fitted_output_rows_for_viewport(viewport_rows, fallback_rows, output_rows)
}

/// Clamp every dynamic height cap to the same column × row budget used by
/// `set_size`. Otherwise a large GTK height request can grow a VTE back beyond
/// the bounded grid immediately after the renderer clamped it.
fn bounded_finished_viewport_rows(cols: i64, requested_rows: i64) -> i64 {
    bounded_finished_vte_geometry(cols, requested_rows.max(1), 0).1
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn pin_vte_to_top(vte: &vte4::Terminal) {
    if vte.search_get_regex().is_some() && vte.has_selection() {
        return;
    }
    if let Some(adj) = vte.vadjustment() {
        adj.set_value(adj.lower());
    }
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn settle_vte_to_top(vte: &vte4::Terminal) {
    pin_vte_to_top(vte);
    // `feed()` updates VTE's scrollback adjustment asynchronously. The
    // immediate pin above can therefore be overwritten when a large batch
    // finishes parsing. Re-pin across two idle/layout passes so a completed
    // block consistently opens at its first line instead of at a sparse tail.
    let vte = vte.clone();
    glib::idle_add_local_once(move || {
        pin_vte_to_top(&vte);
        let vte = vte.clone();
        glib::idle_add_local_once(move || pin_vte_to_top(&vte));
    });
}

/// Convert a block's viewport-relative geometry into an absolute outer-scroll
/// target. All entry points (button, shortcut, context menu, sticky header) use
/// this one calculation so long-block navigation lands identically.
fn block_edge_scroll_target(
    current: f64,
    relative_top: f64,
    block_height: f64,
    page_size: f64,
    lower: f64,
    upper: f64,
    bottom: bool,
) -> f64 {
    let max_value = (upper - page_size).max(lower);
    let absolute_top = current + relative_top;
    let target = if bottom {
        absolute_top + block_height - page_size
    } else {
        absolute_top
    };
    target.clamp(lower, max_value)
}

/// Move the inner terminal and return the unconsumed delta in the original
/// input units. Forward that remainder in the same event: a partial movement
/// at a capped output's edge must not create a dead strip between surfaces.
/// VTE adjustments use rows; precision deltas use pixels, without page scaling.
pub(crate) fn scroll_adjustment_by_input(
    adjustment: &gtk::Adjustment,
    delta: f64,
    surface: bool,
    row_height: f64,
) -> f64 {
    if !delta.is_finite() || delta == 0.0 {
        return 0.0;
    }
    let before = adjustment.value();
    let rows_per_unit = if surface {
        1.0 / row_height.max(1.0)
    } else {
        adjustment
            .step_increment()
            .max(adjustment.page_size() * 0.1)
            .max(1.0)
    };
    if surface {
        let upper = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
        let target = (before + delta * rows_per_unit).clamp(adjustment.lower(), upper);
        adjustment.set_value(target);
    } else {
        scroll_adjustment_by_wheel(adjustment, delta);
    }
    super::scroll_transfer::remaining_delta(delta, before, adjustment.value(), rows_per_unit)
}

pub(crate) fn scroll_adjustment_by_wheel(adj: &gtk::Adjustment, dy: f64) -> bool {
    let Some(target) = scroll_target(
        adj.value(),
        adj.lower(),
        adj.upper(),
        adj.page_size(),
        adj.step_increment(),
        dy,
    ) else {
        return false;
    };
    adj.set_value(target);
    true
}

fn scroll_target(
    value: f64,
    lower: f64,
    upper: f64,
    page_size: f64,
    step_increment: f64,
    dy: f64,
) -> Option<f64> {
    if dy == 0.0 {
        return None;
    }
    let step = step_increment.max(page_size * 0.1).max(1.0);
    let max_value = (upper - page_size).max(lower);
    let target = (value + dy * step).clamp(lower, max_value);
    ((target - value).abs() > f64::EPSILON).then_some(target)
}

#[cfg(all(test, anvil_vte_oracle))]
mod tests {
    #[cfg(anvil_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_heading_uses_retained_text_when_legacy_markup_disagrees() {
        gtk::init().expect("GTK display");
        let mut config = crate::config::Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let command = "  printf value \t\n";
        let card = super::FinishedBlock::new_with_pool(
            1,
            "$ ",
            command,
            Some("\x1b[31mlegacy text from a different command\x1b[0m"),
            "stored result",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
            &[],
            "stored result".len(),
            None,
            super::FinishedBlockPrecomputed::documents(&config, None),
        );
        assert_eq!(
            card.command_surface().unwrap().document_text().as_deref(),
            Some(command)
        );
        assert_eq!(
            card.output_surface().document_text().as_deref(),
            Some("stored result")
        );
        assert!(card.command_vte.is_none());
        assert!(card.output_vte.is_none());
    }

    #[cfg(anvil_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_headings_keep_large_blank_and_control_bearing_commands_as_documents() {
        gtk::init().expect("GTK display");
        let commands = [
            "long heading ".repeat(2000),
            " \t\n ".to_owned(),
            "printf \u{202e}visual\u{1b}control".to_owned(),
            "printf \u{fff0}unknown".to_owned(),
        ];
        for mode in [
            crate::config::TerminalMode::Block,
            crate::config::TerminalMode::Chat,
            crate::config::TerminalMode::Unified,
        ] {
            let mut config = crate::config::Config::safe_defaults();
            config.terminal_mode = mode;
            for command in &commands {
                let mut precomputed = super::FinishedBlockPrecomputed::documents(&config, None);
                // Exercise the production heading route in test builds whose
                // default remains available as the historical VTE oracle.
                precomputed.document_command = true;
                let card = super::FinishedBlock::new_with_pool(
                    1,
                    "$ ",
                    command,
                    Some("\x1b[31munrelated legacy markup\x1b[0m"),
                    "stored result",
                    Some(0),
                    &config,
                    None,
                    None,
                    None,
                    80,
                    &[],
                    "stored result".len(),
                    None,
                    precomputed,
                );
                let expected = jterm_core::review_input::safe_multiline_display(
                    command,
                    jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
                );
                assert!(card.command_vte.is_none());
                assert_eq!(&card.cmd_text, command);
                if command.trim().is_empty() {
                    assert!(card.command_surface().is_none());
                    continue;
                }
                assert_eq!(
                    card.command_surface().unwrap().document_text().as_deref(),
                    Some(expected.as_str())
                );
                let document = card.command_document.as_ref().unwrap();
                assert!(!document.widget().is_editable());
                let buffer = document.widget().buffer();
                buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
                let (start, end) = buffer.selection_bounds().unwrap();
                assert_eq!(buffer.text(&start, &end, true).as_str(), expected);
            }
        }
    }

    #[cfg(anvil_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_output_uses_shared_documents_for_blink_edits_and_empty_control_streams() {
        gtk::init().expect("GTK display");
        for mode in [
            crate::config::TerminalMode::Block,
            crate::config::TerminalMode::Chat,
            crate::config::TerminalMode::Unified,
        ] {
            let mut config = crate::config::Config::safe_defaults();
            config.terminal_mode = mode;
            for (raw, expected) in [
                ("\x1b[5mblinking output\x1b[0m\r\n", "blinking output"),
                ("discarded line\r\x1b[Kfinished value\r\n", "finished value"),
                ("\x1b[31m\x1b[0m", ""),
                ("\x1b[?9999h", ""),
            ] {
                let mut precomputed = super::FinishedBlockPrecomputed::documents(&config, None);
                precomputed.document_command = true;
                precomputed.document_output = true;
                let card = super::FinishedBlock::new_with_pool(
                    1,
                    "$ ",
                    "printf output",
                    None,
                    raw,
                    Some(0),
                    &config,
                    None,
                    None,
                    None,
                    80,
                    &[],
                    raw.len(),
                    None,
                    precomputed,
                );
                assert!(card.output_vte.is_none());
                let surface = card.output_surface();
                assert_eq!(
                    surface.document_text().unwrap().trim_end_matches('\n'),
                    expected
                );
                assert_eq!(card.full_output.borrow().as_str(), raw);
                assert_eq!(card.copy_output_btn.get_sensitive(), !expected.is_empty());
                assert_eq!(card.filter_btn.get_sensitive(), !expected.is_empty());
                let projection = FinishedDocument::project_for_display(raw, (80, 0));
                let output_container = std::iter::successors(
                    card.output_document.as_ref().unwrap().widget().parent(),
                    |widget| widget.parent(),
                )
                .find(|widget| widget.is::<gtk::Overlay>())
                .expect("output container");
                assert_eq!(
                    output_container.get_visible(),
                    !expected.is_empty() || projection.notice().is_some()
                );
                let document = card.output_document.as_ref().unwrap();
                assert!(!document.text().widget().is_editable());
                let buffer = document.text().widget().buffer();
                if !expected.is_empty() {
                    buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
                    let (start, end) = buffer.selection_bounds().unwrap();
                    assert_eq!(
                        buffer.text(&start, &end, true).trim_end_matches('\n'),
                        expected
                    );
                }
            }
        }
    }

    #[cfg(anvil_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_output_keeps_full_capture_and_restores_projection_notices() {
        gtk::init().expect("GTK display");
        let mut config = crate::config::Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let raw = format!("full-capture-prefix\r\n{}", "retained row\r\n".repeat(6000));
        let projection = FinishedDocument::project_for_display(&raw, (80, 0));
        assert!(
            projection.clipped,
            "fixture must exceed the bounded display"
        );
        let card = super::FinishedBlock::new_with_pool(
            1,
            "$ ",
            "many rows",
            None,
            &raw,
            Some(0),
            &config,
            None,
            None,
            None,
            80,
            &[],
            raw.len(),
            None,
            super::FinishedBlockPrecomputed::documents(&config, None),
        );
        assert!(card.output_vte.is_none());
        assert_eq!(
            card.output_surface().document_text().unwrap(),
            projection.document.archive.text
        );
        assert!(card.with_stripped_output(|text| text.contains("full-capture-prefix")));
        assert_eq!(card.full_output.borrow().as_str(), raw);
        let notice = card
            .output_document
            .as_ref()
            .unwrap()
            .widget()
            .first_child()
            .unwrap()
            .first_child()
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        assert!(notice.is_visible());
        assert_eq!(notice.label().as_str(), projection.notice().unwrap());
        assert!(!card
            .output_surface()
            .document_text()
            .unwrap()
            .contains(projection.notice().unwrap()));

        let replay = FinishedDocument::project_for_display(
            "first\r\nsecond\r\n\x1b[1A\r\x1b[Kupdated",
            (80, 24),
        );
        assert!(!replay.clipped);
        let warning = replay
            .notice()
            .expect("cursor operations require a replay notice");
        let frame = replay
            .document
            .attach(&replay.document.archive.text, b"owned record")
            .into_owned();
        let restored_document = jterm_core::screen_replay::FinishedHistoryFrame::read(&frame)
            .document(&replay.document.archive.text)
            .expect("saved projected document");
        let mut retained = finished_block(Some(0));
        retained.output = restored_document.archive.text.clone();
        retained.finished_document = Some(std::sync::Arc::new(restored_document));
        let restored = super::FinishedBlock::from_retained(&retained, &config, 80, None);
        assert!(restored.output_vte.is_none());
        let notice = restored
            .output_document
            .as_ref()
            .unwrap()
            .widget()
            .first_child()
            .unwrap()
            .first_child()
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        assert!(notice.is_visible());
        assert_eq!(notice.label().as_str(), warning);
        assert_eq!(
            restored.output_surface().document_text().unwrap(),
            retained.output
        );
    }

    #[cfg(anvil_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn completed_image_cards_share_the_caption_and_keep_the_picture() {
        use gtk::prelude::*;
        use gtk::{gdk, glib};

        gtk::init().expect("GTK display");
        let mut config = crate::config::Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[0, 255, 0, 255]),
            4,
        )
        .upcast();

        for (caption, expected) in [
            ("caption for plot\r\n", Some("caption for plot")),
            ("", Some("")),
            (
                "\x1b[5mblinking caption\x1b[0m\r\n",
                Some("blinking caption"),
            ),
        ] {
            let card = super::FinishedBlock::new_with_pool(
                1,
                "$ ",
                "draw plot",
                None,
                caption,
                Some(0),
                &config,
                None,
                None,
                None,
                80,
                std::slice::from_ref(&texture),
                caption.len(),
                None,
                super::FinishedBlockPrecomputed::documents(&config, None),
            );
            let output = card.output_surface();
            assert_eq!(output.document_text().as_deref(), expected);
            assert_eq!(card.output_vte.is_none(), expected.is_some());
            let pictures =
                std::iter::successors(card.content.first_child(), |widget| widget.next_sibling())
                    .find(|widget| widget.has_css_class("block-images"))
                    .expect("finished card image box");
            let picture = pictures
                .first_child()
                .and_downcast::<gtk::Picture>()
                .expect("the original image is mounted below the caption");
            assert_eq!(
                picture.paintable(),
                Some(texture.clone().upcast::<gdk::Paintable>())
            );

            let window = gtk::Window::builder().child(card.widget()).build();
            window.present();
            while glib::MainContext::default().iteration(false) {}
            assert!(picture.is_mapped());
            assert_eq!(output.widget().is_mapped(), !caption.is_empty());
            assert!(card.set_collapsed(true));
            assert!(!picture.is_mapped());
            assert!(!output.widget().is_mapped());
            assert!(card.set_collapsed(false));
            assert!(picture.is_mapped());
            assert_eq!(output.widget().is_mapped(), !caption.is_empty());
            window.close();
        }
    }

    #[test]
    fn live_clip_pixels_include_insets_without_adding_a_terminal_row() {
        for insets in [0, 2, 14, 60] {
            for cell_h in [1, 12, 25] {
                for rows in [1, 6, 31] {
                    let visible = super::live_rows_height_px(cell_h, rows, insets);
                    assert_eq!(visible - insets, rows as i32 * cell_h);
                    let grid = visible + cell_h - 1;
                    assert_eq!((grid - insets) / cell_h, rows as i32);
                    // Before the fix, 31 rows of 25px clipped the default
                    // 1px top inset. Both zero and nonzero CSS boxes fit now.
                    assert!(insets / 2 + rows as i32 * cell_h <= visible);
                }
            }
        }
        assert_eq!(super::live_rows_height_px(25, 31, 2), 777);
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn live_clip_reserves_css_insets_without_an_extra_grid_row() {
        use gtk::prelude::*;
        use vte4::TerminalExt;
        gtk::init().expect("gtk init");
        let active = super::ActiveBlock::new_legacy(
            &crate::config::Config::safe_defaults(),
            Rc::new(RefCell::new(std::collections::VecDeque::new())),
        );
        active.legacy_surface().add_css_class("ssh-inset-fixture");
        assert_eq!(active.legacy_surface().yalign(), vte4::Align::Start);
        let display = gtk::prelude::WidgetExt::display(active.legacy_surface());
        let provider = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
        let window = gtk::Window::builder()
            .default_width(800)
            .default_height(700)
            .child(active.widget())
            .build();
        window.present();
        let settle = || {
            let context = gtk::glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
            while std::time::Instant::now() < deadline {
                while context.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        for padding in [0, 7] {
            provider.load_from_string(&format!(
                ".ssh-inset-fixture {{ padding: {padding}px; border: 0; margin: 0; }}"
            ));
            settle();
            let insets = super::terminal_vertical_insets(active.legacy_surface());
            assert_eq!(insets, 2 * padding);
            let cell_h = active.legacy_surface().char_height() as i32;
            for visible_rows in [6, 12, 24] {
                active.set_live_geometry(cell_h, 24, visible_rows);
                settle();
                assert_eq!(
                    active.legacy_surface().row_count(),
                    24,
                    "CSS must not create or remove a PTY grid row"
                );
                let clip = active.live_clip();
                let terminal_bounds = active.vte_overlay.compute_bounds(&clip).unwrap();
                let rail_bounds = active.live_scrollbar.compute_bounds(&clip).unwrap();
                assert!(terminal_bounds.x() + terminal_bounds.width() <= rail_bounds.x() + 0.01);
                let columns = active.legacy_surface().column_count();
                let rail = active.live_scrollbar.adjustment();
                rail.configure(0.0, 0.0, 100.0, 1.0, 24.0, 24.0);
                active.set_live_geometry(cell_h, 24, visible_rows);
                settle();
                assert_eq!(active.legacy_surface().column_count(), columns);

                let origin = active
                    .legacy_surface()
                    .compute_point(&active.live_clip(), &gtk::graphene::Point::new(0.0, 0.0))
                    .expect("shared clip ancestor");
                assert!(
                    origin.y() + (visible_rows as i32 * cell_h) as f32
                        <= active.live_clip().height() as f32,
                    "padding={padding}, origin={}, rows={visible_rows}, cell={cell_h}, clip={}",
                    origin.y(),
                    active.live_clip().height()
                );
            }
        }
        window.close();
        gtk::style_context_remove_provider_for_display(&display, &provider);
    }

    use super::*;

    #[test]
    fn finished_output_notice_pins_shared_earlier_output_string_and_tooltip() {
        assert_eq!(
            OUTPUT_HEAD_DROPPED_NOTICE,
            jterm_core::output_notice::EARLIER_OUTPUT_NOT_RETAINED
        );
        assert_eq!(
            output_head_dropped_tooltip(),
            jterm_core::output_notice::FinishedOutputNotice::EarlierNotRetained.tooltip()
        );
        assert_eq!(
            jterm_core::output_notice::known_output_notice(OUTPUT_HEAD_DROPPED_NOTICE),
            Some(OUTPUT_HEAD_DROPPED_NOTICE)
        );
        assert!(jterm_core::output_notice::known_output_notice("<b>forged</b>").is_none());
    }

    /// Anvil's disk schema is the bool `output_head_dropped` (Earlier only).
    /// Truncated / PartlyRetained stay in the shared known set for forge's
    /// `Option<String>` persistence, but BlockData must not grow a string
    /// notice column — closing the remaining output_notice schema gap by
    /// pinning the intentional asymmetry.
    #[test]
    fn anvil_disk_schema_keeps_earlier_only_while_core_knows_all_three() {
        assert!(jterm_core::output_notice::known_output_notice(
            jterm_core::output_notice::OUTPUT_TEXT_TRUNCATED
        )
        .is_some());
        assert!(jterm_core::output_notice::known_output_notice(
            jterm_core::output_notice::OUTPUT_PARTLY_RETAINED
        )
        .is_some());
        let block = finished_block(Some(0));
        assert!(!block.output_head_dropped);
        // Compile-time shape: the bool field is the persistence API.
        let _: bool = block.output_head_dropped;
    }

    #[test]
    fn a_recycled_card_shell_drops_every_status_stripe() {
        for status in [
            BlockStatus::Background,
            BlockStatus::Succeeded,
            BlockStatus::Failed(1),
            BlockStatus::Interrupted(130),
            BlockStatus::Interrupted(148),
            BlockStatus::Unreported,
        ] {
            assert!(
                BlockStatus::STRIPE_CLASSES.contains(&status.stripe_class()),
                "{status:?}"
            );
        }
    }

    fn legacy_filter_output_lines(
        full: &str,
        query: &str,
        use_regex: bool,
        case_sensitive: bool,
        invert: bool,
        context: usize,
    ) -> String {
        if query.is_empty() {
            return full.to_string();
        }
        let re = if use_regex {
            match regex::RegexBuilder::new(query)
                .case_insensitive(!case_sensitive)
                .build()
            {
                Ok(re) => Some(re),
                Err(_) => return full.to_string(),
            }
        } else {
            None
        };
        let lines: Vec<&str> = full.lines().collect();
        let matches_line = |line: &str| -> bool {
            let hit = if let Some(ref re) = re {
                re.is_match(line)
            } else if case_sensitive {
                line.contains(query)
            } else {
                contains_case_insensitive(line.as_bytes(), query.as_bytes())
            };
            hit ^ invert
        };
        let mut keep = vec![false; lines.len()];
        for (i, line) in lines.iter().enumerate() {
            if matches_line(line) {
                let lo = i.saturating_sub(context);
                let hi = (i + context + 1).min(lines.len());
                for slot in keep.iter_mut().take(hi).skip(lo) {
                    *slot = true;
                }
            }
        }
        lines
            .iter()
            .zip(keep.iter())
            .filter_map(|(line, kept)| kept.then_some(*line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn reset_visual_row_cache_counters() {
        OUTPUT_VISUAL_ROWS_CACHE_HITS.with(|hits| hits.set(0));
        OUTPUT_VISUAL_ROWS_CACHE_MISSES.with(|misses| misses.set(0));
    }

    fn visual_row_cache_counters() -> (usize, usize) {
        let hits = OUTPUT_VISUAL_ROWS_CACHE_HITS.with(Cell::get);
        let misses = OUTPUT_VISUAL_ROWS_CACHE_MISSES.with(Cell::get);
        (hits, misses)
    }

    fn spin_main_context_until(condition: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let started = std::time::Instant::now();
        while !condition() && started.elapsed() < std::time::Duration::from_secs(2) {
            while context.iteration(false) {}
        }
        assert!(
            condition(),
            "GTK condition did not settle before the deadline"
        );
    }

    fn spin_main_context_for(duration: std::time::Duration) {
        let done = Rc::new(Cell::new(false));
        let done_for_timeout = done.clone();
        glib::timeout_add_local_once(duration, move || done_for_timeout.set(true));
        spin_main_context_until(|| done.get());
    }

    fn find_search_entry(widget: &gtk::Widget) -> Option<gtk::SearchEntry> {
        if let Ok(entry) = widget.clone().downcast::<gtk::SearchEntry>() {
            return Some(entry);
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(entry) = find_search_entry(&current) {
                return Some(entry);
            }
            child = current.next_sibling();
        }
        None
    }

    #[test]
    #[ignore = "requires isolated DISPLAY; real VTE, clipboard and frame clock"]
    fn reference_block_preserves_fold_filter_copy_and_cached_gutter() {
        gtk::init().expect("gtk init");
        let mut config = Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        config.finished_block_viewport_rows = 6;
        super::super::install_block_css(&config);
        let output = (1..=96)
            .map(|index| format!("\x1b[36mkeep-{index:03}\x1b[0m payload\r\n"))
            .collect::<String>();
        let card = FinishedBlock::new(
            719,
            "$ ",
            "printf native-component-proof",
            None,
            &output,
            Some(0),
            &config,
            Some(7),
            None,
            None,
            80,
        );
        let owner = super::super::organism_settings_test_view_for_mode(
            crate::config::TerminalMode::Block,
            None,
        );
        card.connect_actions(
            &owner.verified_submission,
            &owner.bracketed_paste,
            &owner.active,
        );
        assert!(card.widget().has_css_class("block-reference-card"));
        let scroll = gtk::ScrolledWindow::builder().child(card.widget()).build();
        let window = gtk::Window::builder()
            .default_width(900)
            .default_height(640)
            .child(&scroll)
            .build();
        window.present();
        spin_main_context_until(|| card.output_vte_for_test().is_mapped());
        spin_main_context_for(std::time::Duration::from_millis(120));
        let expanded_height = card.widget().height();
        assert!(expanded_height > 40);

        // Copy uses the actual action/native clipboard. Painted numbers and
        // ANSI decoration must never become command-output bytes.
        card.copy_output_btn.emit_clicked();
        let copied = glib::MainContext::default()
            .block_on(card.output_vte_for_test().clipboard().read_text_future())
            .expect("native clipboard read")
            .expect("copied output");
        assert_eq!(copied.as_str(), strip_ansi(&output));

        // More and keyboard folding share this exact closure. A hidden
        // collapse button still needs a strong native parent to own it.
        (card.toggle_collapsed)();
        assert!(card.is_output_collapsed());
        spin_main_context_until(|| !card.output_vte_for_test().is_mapped());
        (card.toggle_collapsed)();
        assert!(!card.is_output_collapsed());
        spin_main_context_until(|| card.output_vte_for_test().is_mapped());
        spin_main_context_for(std::time::Duration::from_millis(120));
        assert_eq!(card.widget().height(), expanded_height);

        (card.toggle_filter)();
        let entry = find_search_entry(card.widget().upcast_ref()).expect("native filter entry");
        let filter_row = entry.parent().expect("filter row");
        assert_eq!(filter_row.parent(), Some(card.content.clone().upcast()));
        assert_eq!(card.header_row.next_sibling(), Some(filter_row.clone()));
        let generation = card.displayed_generation.get();
        entry.set_text("keep-003");
        spin_main_context_until(|| card.displayed_generation.get() != generation);
        assert_eq!(
            strip_ansi(
                card.displayed_output
                    .borrow()
                    .as_deref()
                    .expect("filtered view")
            ),
            "keep-003 payload"
        );
        (card.toggle_filter)();
        spin_main_context_until(|| card.displayed_output.borrow().is_none());
        spin_main_context_for(std::time::Duration::from_millis(120));
        assert_eq!(&*card.full_output.borrow(), &output);

        // A repeated native draw/scroll is not a new display generation.
        // Keep the existing scan counter strict, including gutter scans.
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));
        for _ in 0..4 {
            card.widget().queue_draw();
            spin_main_context_for(std::time::Duration::from_millis(25));
        }
        if let Some(adjustment) = card.output_vte_for_test().vadjustment() {
            adjustment
                .set_value((adjustment.upper() - adjustment.page_size()).max(adjustment.lower()));
        }
        spin_main_context_for(std::time::Duration::from_millis(50));
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| {
            assert_eq!(
                calls.get(),
                0,
                "draw/scroll must reuse the existing gutter generation"
            );
        });
        window.close();
        while glib::MainContext::default().iteration(false) {}
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn unmapped_refit_skips_output_row_scan() {
        gtk::init().expect("gtk init");
        let block = FinishedBlock::new(
            1,
            "$ ",
            "cat huge.log",
            None,
            &"wide 界 output\n".repeat(100_000),
            Some(0),
            &Config::safe_defaults(),
            None,
            None,
            None,
            80,
        );
        assert!(!block.output_vte_for_test().is_mapped());
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));

        assert_eq!(block.refit_output_to_viewport(), None);
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| {
            assert_eq!(
                calls.get(),
                0,
                "an off-screen refit must return before scanning its transcript"
            )
        });

        // The skipped cap is not lost: the card's map handler performs the
        // deferred measurement against its actual ScrolledWindow ancestor.
        let scrolled = gtk::ScrolledWindow::builder()
            .min_content_width(640)
            .min_content_height(320)
            .child(block.widget())
            .build();
        let window = gtk::Window::builder().child(&scrolled).build();
        reset_visual_row_cache_counters();
        window.present();
        spin_main_context_until(|| block.output_vte_for_test().is_mapped());
        let (hits, misses) = visual_row_cache_counters();
        assert_eq!(hits + misses, 1, "map resolves output rows exactly once");
        assert!(block.dynamic_viewport_rows.get() > 0);
        window.close();
        while glib::MainContext::default().iteration(false) {}
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn a_card_built_on_an_interrupted_cards_shell_carries_only_its_own_stripe() {
        gtk::init().expect("gtk init");
        let config = Config::safe_defaults();
        let card = |exit_code, recycled| {
            FinishedBlock::new_with_pool(
                1,
                "$ ",
                "codex",
                None,
                "out",
                exit_code,
                &config,
                None,
                None,
                None,
                80,
                &[],
                3,
                recycled,
                FinishedBlockPrecomputed::default(),
            )
        };
        let interrupted = card(Some(148), None);
        let shell = interrupted.widget().clone();
        assert!(shell.has_css_class("block-interrupted"));
        drop(interrupted);
        let succeeded = card(Some(0), Some(shell));
        let stripes: Vec<_> = BlockStatus::STRIPE_CLASSES
            .into_iter()
            .filter(|class| succeeded.widget().has_css_class(class))
            .collect();
        assert_eq!(stripes, ["block-success"]);
    }

    /// The finished card is a real VTE fed the replay's serialized frame, so
    /// what it holds after VTE processes the feed is what the user reads.
    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn a_finished_codex_card_keeps_the_history_inserted_above_its_viewport() {
        use gtk::gio;
        use gtk::gio::prelude::*;

        gtk::init().expect("gtk init");
        // Real bytes at 16 rows, then a synthetic session on a 40-row screen:
        // taller than the card's 32-row probe grid, which is what garbled a
        // raw feed.
        let mut transcript = crate::block_view::replay_captured_output(
            include_bytes!("../../tests/fixtures/codex-16rows.bin"),
            false,
            (120, 16),
        )
        .with_ansi;
        transcript.push_str("\r\n");
        transcript.push_str(
            &crate::block_view::replay_captured_output(
                &crate::block_view::tests::synth_codex_session(150, 40, 6),
                false,
                (120, 40),
            )
            .with_ansi,
        );
        let block = FinishedBlock::new(
            1,
            "$ ",
            "codex",
            None,
            &transcript,
            Some(0),
            &Config::safe_defaults(),
            None,
            None,
            None,
            120,
        );
        let scrolled = gtk::ScrolledWindow::builder()
            .min_content_width(1200)
            .min_content_height(600)
            .child(block.widget())
            .build();
        let window = gtk::Window::builder().child(&scrolled).build();
        window.present();
        spin_main_context_until(|| block.output_vte_for_test().is_mapped());
        let card_text = || {
            let stream = gio::MemoryOutputStream::new_resizable();
            block
                .output_vte_for_test()
                .write_contents_sync(&stream, vte4::WriteFlags::Default, gio::Cancellable::NONE)
                .expect("VTE writes its contents");
            stream.close(gio::Cancellable::NONE).expect("close");
            String::from_utf8_lossy(&stream.steal_as_bytes()).into_owned()
        };
        spin_main_context_until(|| card_text().contains("codex resume 0199"));
        let text = card_text();
        let mut needles = vec![
            "Tip: Try the Desktop app on Linux".to_string(),
            "usage limit".to_string(),
        ];
        needles.extend((0..150).map(|n| format!("history line {n:03}")));
        let mut from = 0;
        for needle in &needles {
            let at = text[from..]
                .find(needle.as_str())
                .unwrap_or_else(|| panic!("{needle:?} missing or out of order:\n{text}"));
            from += at + needle.len();
        }
        assert!(
            !text.contains("Working ("),
            "no stale viewport rows:\n{text}"
        );
        window.close();
        while glib::MainContext::default().iteration(false) {}
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn earlier_output_notice_follows_the_flag_and_the_fold() {
        gtk::init().expect("gtk init");
        let config = Config::safe_defaults();
        let block = FinishedBlock::new(
            2,
            "$ ",
            "codex",
            None,
            "tail\n",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );
        assert!(
            !block.output_notice.is_visible(),
            "a whole capture says nothing"
        );

        block.set_output_head_dropped(true);
        assert!(block.output_notice.is_visible());
        assert_eq!(block.output_notice.text(), OUTPUT_HEAD_DROPPED_NOTICE);
        assert_eq!(
            block.output_notice.tooltip_text().as_deref(),
            Some(output_head_dropped_tooltip())
        );

        (block.toggle_collapsed)();
        assert!(!block.output_notice.is_visible(), "folds with the output");
        (block.toggle_collapsed)();
        assert!(block.output_notice.is_visible(), "and comes back with it");

        // Pooled shells are rebuilt, but the setter must also take it back off.
        block.set_output_head_dropped(false);
        assert!(!block.output_notice.is_visible());

        let empty = FinishedBlock::new(
            3,
            "$ ",
            "true",
            None,
            "",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );
        empty.set_output_head_dropped(true);
        assert!(
            !empty.output_notice.is_visible(),
            "no notice over output that is not shown"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn only_an_untrusted_record_wears_a_lifecycle_chip() {
        gtk::init().expect("gtk init");
        let config = Config::safe_defaults();
        let block = FinishedBlock::new(
            6,
            "$ ",
            "make",
            None,
            "built\n",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );

        block.set_lifecycle(BlockLifecycleHealth::Healthy, None);
        assert!(!block.lifecycle_chip.is_visible());

        block.set_lifecycle(BlockLifecycleHealth::Degraded, Some("no end marker"));
        assert!(block.lifecycle_chip.is_visible());
        assert_eq!(block.lifecycle_chip.text(), "inferred");
        assert_eq!(
            block.lifecycle_chip.tooltip_text().as_deref(),
            Some("no end marker"),
            "the explanation belongs on the chip, where no other tooltip shadows it"
        );

        // Card shells are pooled, so the healthy record that reuses this one
        // has to be able to take the mark back off.
        block.set_lifecycle(BlockLifecycleHealth::Healthy, None);
        assert!(!block.lifecycle_chip.is_visible());
        assert_eq!(block.lifecycle_chip.tooltip_text(), None);

        // Background output never ran a command, so it has no completion to
        // doubt — and its header already says what it is.
        let background = FinishedBlock::new(
            7, "$ ", "", None, "async\n", None, &config, None, None, None, 80,
        );
        assert!(background.command_vte.is_none());
        assert!(!background.output_vte_for_test().is_input_enabled());
        background.set_lifecycle(BlockLifecycleHealth::Degraded, Some("no end marker"));
        assert!(!background.lifecycle_chip.is_visible());
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn the_selection_hint_sits_on_the_spacers_left() {
        use gtk::prelude::*;

        gtk::init().expect("gtk init");
        let card = FinishedBlock::new(
            1,
            "$ ",
            "cargo test",
            None,
            "ok\r\n",
            Some(0),
            &Config::safe_defaults(),
            Some(5),
            Some(1_700_000_000_000),
            None,
            80,
        );

        let hint_widget: gtk::Widget = card.selection_hint.clone().upcast();
        let mut hint_index = None;
        let mut spacer_index = None;
        let mut index = 0;
        let mut child = card.header_row.first_child();
        while let Some(widget) = child {
            if widget == hint_widget {
                hint_index = Some(index);
            } else if spacer_index.is_none() && widget.hexpands() {
                spacer_index = Some(index);
            }
            child = widget.next_sibling();
            index += 1;
        }

        let hint_index = hint_index.expect("header carries the selection hint");
        let spacer_index = spacer_index.expect("header carries an expanding spacer");
        assert!(
            hint_index < spacer_index,
            "hint at {hint_index} must precede spacer at {spacer_index}"
        );
        assert_eq!(
            card.selection_hint.max_width_chars(),
            super::super::SELECTION_HINT_MAX_CHARS,
            "the natural-width cap must not permanently hide the final action"
        );
        assert_eq!(
            card.selection_hint.width_chars(),
            super::super::SELECTION_HINT_MIN_CHARS,
            "a narrow header must reserve the complete Escape affordance"
        );

        assert!(
            !card.action_box.is_sensitive(),
            "a faded action strip must not participate in keyboard focus"
        );
        reveal_block_actions(&card.action_box, true);
        assert!(card.action_box.is_sensitive());
        assert!(card.action_box.can_target());
        reveal_block_actions(&card.action_box, false);
        assert!(!card.action_box.is_sensitive());
        assert!(!card.action_box.can_target());

        card.selection_hint
            .set_text(super::super::SELECTION_HINT_RUN);
        card.selection_hint.set_visible(true);
        let refusal = "Esc cancel  ·  Prompt has input  ·  nothing recalled".to_string();
        super::super::flash_finished_selection_refusal(
            std::slice::from_ref(&card),
            Some(1),
            refusal.clone(),
        );
        assert_eq!(card.selection_hint.text().as_str(), refusal);
        assert_eq!(
            card.selection_hint.tooltip_text().as_deref(),
            Some(refusal.as_str())
        );
        assert_eq!(
            card.selection_hint.accessible_role(),
            gtk::AccessibleRole::Status
        );

        let loop_ = glib::MainLoop::new(None, false);
        let quit = loop_.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(1_700), move || {
            quit.quit();
        });
        loop_.run();
        assert_eq!(
            card.selection_hint.text().as_str(),
            super::super::SELECTION_HINT_RUN
        );
        assert_eq!(card.selection_hint.tooltip_text(), None);
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn search_reads_the_filtered_view_and_falls_back_to_the_superset() {
        gtk::init().expect("gtk init");
        let transcript = "keep one\ndrop two\nkeep three\n";
        let block = FinishedBlock::new(
            5,
            "$ ",
            "cargo test",
            None,
            transcript,
            Some(0),
            &Config::safe_defaults(),
            None,
            None,
            None,
            80,
        );
        assert_eq!(
            block.with_searchable_output(str::to_string),
            transcript,
            "an unfiltered card searches its whole transcript"
        );

        // What the filter does to a card: swap in the visible subset. A hit
        // counted in `drop two` cannot be stepped to in the VTE, and the find
        // pass treats that failure as "no matches" for the whole session.
        let filtered = "keep one\nkeep three\n";
        *block.displayed_output.borrow_mut() = Some(filtered.to_string());
        assert_eq!(block.with_searchable_output(str::to_string), filtered);

        // The filter's own re-render holds this cell mutably on the same main
        // loop. The fallback is this card's superset — never another card's
        // text, and never a panic.
        let rendering = block.displayed_output.borrow_mut();
        assert_eq!(block.with_searchable_output(str::to_string), transcript);
        drop(rendering);
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn block_density_switches_on_widgets_that_already_exist() {
        gtk::init().expect("gtk init");
        let config = Config::safe_defaults();
        assert!(
            !config.block_compact,
            "the default density is the roomy one"
        );
        let block = FinishedBlock::new(
            4,
            "$ ",
            "echo density",
            None,
            "density\n",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );

        // Card margins are GTK properties, not CSS, so the class alone proves
        // nothing: the setting used to reach only panes built after it changed,
        // and a switch that repainted the class while leaving the spacing would
        // look exactly as wrong.
        let roomy = (
            block.widget().margin_top(),
            block.widget().margin_start(),
            block.header_row.margin_start(),
            block.header_row.margin_top(),
        );
        assert!(!block.widget().has_css_class("block-compact"));
        assert_eq!(roomy.0 + block.widget().margin_bottom(), 4);

        // Virtualize before switching: the explicit height request and its
        // parallel BlockData model used to stay at roomy density forever.
        let roomy_placeholder = block.set_virtualized(true);
        let mut block_data = VecDeque::from([finished_block(Some(0))]);
        block_data[0].estimated_height = roomy_placeholder;
        apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, true);
        let compact_placeholder = roomy_placeholder - 9;
        assert_eq!(block_data[0].estimated_height, compact_placeholder);
        assert_eq!(block.widget().height_request(), compact_placeholder);
        let compact = (
            block.widget().margin_top(),
            block.widget().margin_start(),
            block.header_row.margin_start(),
            block.header_row.margin_top(),
        );
        assert!(block.widget().has_css_class("block-compact"));
        assert_eq!(compact.0 + block.widget().margin_bottom(), 2);
        assert!(
            compact.0 < roomy.0
                && compact.1 < roomy.1
                && compact.2 < roomy.2
                && compact.3 < roomy.3,
            "compact must tighten every margin: {compact:?} vs {roomy:?}"
        );

        apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, false);
        assert_eq!(block_data[0].estimated_height, roomy_placeholder);
        assert_eq!(block.widget().height_request(), roomy_placeholder);
        assert!(!block.widget().has_css_class("block-compact"));
        assert_eq!(
            (
                block.widget().margin_top(),
                block.widget().margin_start(),
                block.header_row.margin_start(),
                block.header_row.margin_top(),
            ),
            roomy,
            "switching back must restore construction's own margins"
        );

        // A filter removes a card from the metadata document. Its private
        // placeholder adopts the new density for a later reveal, while the
        // zero-height sentinel remains absent from scrolling calculations.
        block_data[0].estimated_height = 0;
        apply_finished_card_density(std::slice::from_ref(&block), &mut block_data, true);
        assert_eq!(block_data[0].estimated_height, 0);
        assert_eq!(block.widget().height_request(), compact_placeholder);

        // The live input cell carries the density as a class only; its height
        // comes from `BLOCK_ACTIVE_COMPACT_VCHROME_PX` via the same class.
        let live = ActiveBlock::new_legacy(&config, Rc::new(RefCell::new(VecDeque::new())));
        assert!(!live.widget().has_css_class("block-compact"));
        live.set_compact(true);
        assert!(live.widget().has_css_class("block-compact"));
        live.set_compact(false);
        assert!(!live.widget().has_css_class("block-compact"));

        // Existing correction/review, suggestion and Agent notice trees are
        // not FinishedBlocks. Their stable assistant roles must still update
        // all imperative outer/header/body margins in place.
        for (role, body_class, compact_bottom) in [
            ("command-review-standalone", Some("command-review-body"), 7),
            ("command-suggestion", None, 7),
            ("block-agent", None, 6),
        ] {
            let assistant = gtk::Box::new(gtk::Orientation::Vertical, 0);
            assistant.add_css_class("block-finished");
            assistant.add_css_class("block-assistant");
            assistant.add_css_class(role);
            assistant.set_margin_top(4);
            assistant.set_margin_start(8);
            let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            header.add_css_class("block-header");
            header.set_margin_top(6);
            header.set_margin_start(12);
            assistant.append(&header);
            let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
            if let Some(body_class) = body_class {
                body.add_css_class(body_class);
            }
            body.set_margin_start(12);
            body.set_margin_bottom(11);
            assistant.append(&body);

            assert!(apply_inline_assistant_density(assistant.upcast_ref(), true));
            assert!(assistant.has_css_class("block-compact"));
            assert_eq!(assistant.margin_top(), 1);
            assert_eq!(header.margin_start(), 8);
            assert_eq!(header.margin_top(), 3);
            assert_eq!(body.margin_start(), 8);
            assert_eq!(body.margin_bottom(), compact_bottom);

            assert!(apply_inline_assistant_density(
                assistant.upcast_ref(),
                false
            ));
            assert!(!assistant.has_css_class("block-compact"));
            assert_eq!(assistant.margin_top(), 2);
            assert_eq!(header.margin_start(), 12);
            assert_eq!(header.margin_top(), 6);
            assert_eq!(body.margin_start(), 12);
            assert_eq!(body.margin_bottom(), compact_bottom + 4);
        }
    }

    #[test]
    fn finished_height_estimator_accounts_for_density_chrome() {
        let roomy = Config::safe_defaults();
        let mut compact = roomy.clone();
        compact.block_compact = true;
        assert_eq!(
            estimated_finished_block_height(&compact, 17),
            estimated_finished_block_height(&roomy, 17) - 9
        );
    }

    #[test]
    fn reference_empty_output_has_no_phantom_document_row() {
        let mut config = Config::safe_defaults();
        config.terminal_mode = crate::config::TerminalMode::Block;
        let header_only = estimated_finished_block_height(&config, 0);
        assert_eq!(
            estimated_finished_block_height_for_text(&config, "", 80),
            header_only
        );
        assert_eq!(
            estimated_finished_block_height_for_rows(&config, 0, 80),
            header_only
        );
        assert!(estimated_finished_block_height_for_rows(&config, 1, 80) > header_only);
    }

    #[test]
    fn finished_refit_preserves_current_density_and_saturates() {
        for rows in [1, 3, 30, 1000] {
            assert_eq!(
                finished_card_refit_height(rows, 20, false)
                    - finished_card_refit_height(rows, 20, true),
                9
            );
        }
        assert_eq!(
            finished_card_refit_height(i64::MAX, i32::MAX, true),
            i32::MAX
        );
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn output_scrollbar_visibility_cannot_change_the_terminal_width() {
        gtk::init().expect("gtk init");
        let block = FinishedBlock::new(
            3,
            "$ ",
            "cat transcript.log",
            None,
            &"ordinary output line\n".repeat(400),
            Some(0),
            &Config::safe_defaults(),
            None,
            None,
            None,
            80,
        );
        let scrolled = gtk::ScrolledWindow::builder()
            .min_content_width(800)
            .min_content_height(400)
            .child(block.widget())
            .build();
        let window = gtk::Window::builder().child(&scrolled).build();
        window.present();
        spin_main_context_until(|| {
            block.output_vte_for_test().is_mapped() && block.output_vte_for_test().width() > 0
        });

        // Whether this scrollbar is shown is decided from VTE's ring measured
        // against the visible page — a quantity the terminal's own width
        // produces. A scrollbar that took layout width would therefore move the
        // input of the decision that showed it: hide it, the terminal widens,
        // the ring rewraps to fewer rows, the ring stops overflowing, and the
        // next frame hides it again. That cycle closes inside GTK, so no
        // render-stamp guard can break it; the width edge has to not exist.
        block.output_scrollbar.set_visible(true);
        spin_main_context_for(std::time::Duration::from_millis(60));
        let with_scrollbar = block.output_vte_for_test().width();
        block.output_scrollbar.set_visible(false);
        spin_main_context_for(std::time::Duration::from_millis(60));
        let without_scrollbar = block.output_vte_for_test().width();

        assert!(
            with_scrollbar > 0,
            "the output terminal was never allocated"
        );
        assert_eq!(
            with_scrollbar, without_scrollbar,
            "the per-block scrollbar must not take width from its own terminal"
        );

        let overlay = block
            .output_scrollbar
            .parent()
            .and_then(|parent| parent.downcast::<gtk::Overlay>().ok())
            .expect("the scrollbar rides an overlay, not a box sibling");
        assert!(
            !overlay.is_measure_overlay(&block.output_scrollbar),
            "an overlay that is measured would put the width edge back"
        );

        window.close();
        while glib::MainContext::default().iteration(false) {}
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn visual_row_cache_covers_filter_remap_expand_and_resize_refit() {
        gtk::init().expect("gtk init");
        let mut config = Config::safe_defaults();
        config.finished_block_viewport_rows = 12;
        config.finished_block_max_expanded_rows = 200;
        let output = (0..2_000)
            .map(|index| {
                if index % 2 == 0 {
                    format!("keep {index:04} wide 界 transcript payload")
                } else {
                    format!("drop {index:04} ordinary transcript payload")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let block = FinishedBlock::new(
            2,
            "$ ",
            "cat mixed.log",
            None,
            &output,
            Some(0),
            &config,
            None,
            None,
            None,
            100,
        );
        let scrolled = gtk::ScrolledWindow::builder().child(block.widget()).build();
        let window = gtk::Window::builder()
            .default_width(900)
            .default_height(420)
            .child(&scrolled)
            .build();
        window.present();
        spin_main_context_until(|| block.output_vte_for_test().is_mapped());

        (block.toggle_filter)();
        let root = block.widget().clone().upcast::<gtk::Widget>();
        let filter_entry = find_search_entry(&root).expect("finished block filter entry");
        let generation_before_query = block.displayed_generation.get();
        reset_visual_row_cache_counters();
        filter_entry.set_text("drop");
        filter_entry.set_text("keep");
        spin_main_context_until(|| block.displayed_generation.get() != generation_before_query);
        let filtered_generation = block.displayed_generation.get();
        spin_main_context_for(
            FINISHED_OUTPUT_FILTER_DEBOUNCE + std::time::Duration::from_millis(50),
        );
        assert_eq!(
            block.displayed_generation.get(),
            filtered_generation,
            "a cancelled query timeout must not publish after the quiet winner",
        );
        let displayed = block.displayed_output.borrow();
        let filtered_text = displayed.as_deref().expect("filter display override");
        assert!(filtered_text.lines().all(|line| line.contains("keep")));
        drop(displayed);
        let filtered_entry = block.visual_rows_cache.get().expect("filtered rows cached");
        assert_eq!(filtered_entry.displayed_generation, filtered_generation);
        assert!(visual_row_cache_counters().1 >= 1, "filter text must miss");

        reset_visual_row_cache_counters();
        block.set_virtualized(true);
        spin_main_context_until(|| !block.output_vte_for_test().is_mapped());
        block.set_virtualized(false);
        spin_main_context_until(|| block.output_vte_for_test().is_mapped());
        assert_eq!(
            visual_row_cache_counters(),
            (1, 0),
            "same-width filtered remap must reuse cached rows",
        );

        reset_visual_row_cache_counters();
        block.expand_btn.emit_clicked();
        while glib::MainContext::default().iteration(false) {}
        assert_eq!(
            visual_row_cache_counters(),
            (1, 0),
            "expand must reuse the current displayed rows",
        );

        let old_cols = effective_render_cols(block.output_vte_for_test(), block.cols);
        window.set_default_size(320, 420);
        window.queue_resize();
        spin_main_context_until(|| {
            effective_render_cols(block.output_vte_for_test(), block.cols) < old_cols
        });
        let new_cols = effective_render_cols(block.output_vte_for_test(), block.cols);
        reset_visual_row_cache_counters();
        assert!(block.refit_output_to_viewport().is_some());
        assert_eq!(
            visual_row_cache_counters(),
            (0, 1),
            "a real column change must refresh wrapped rows",
        );
        assert_eq!(
            block
                .visual_rows_cache
                .get()
                .expect("resized rows cached")
                .effective_cols,
            new_cols,
        );

        reset_visual_row_cache_counters();
        let _ = block.refit_output_to_viewport();
        assert_eq!(
            visual_row_cache_counters(),
            (1, 0),
            "same-width refit must reuse cached rows",
        );

        window.close();
        while glib::MainContext::default().iteration(false) {}
    }

    fn finished_block(exit_code: Option<i32>) -> BlockData {
        BlockData {
            id: 1,
            prompt: "$ ".to_string(),
            cmd: "make".to_string(),
            cmd_markup: None,
            output: "built".to_string(),
            exit_code,
            lifecycle_schema: BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 1,
            line_count: 1,
            start_time_ms: None,
            end_time_ms: None,
            duration_ms: None,
            cwd: None,
            cols: 80,
            command_exact: true,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        }
    }

    #[test]
    fn retention_plan_accepts_an_exact_byte_limit() {
        let plan = completed_block_retention_plan(&[(11, 40), (12, 60)], 10, 100);
        assert_eq!(plan.evict_prefix, 0);
        assert_eq!(plan.retained_count, 2);
        assert_eq!(plan.retained_estimated_bytes, 100);
        assert_eq!(plan.byte_budget_evictions, 0);
        assert!(!plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retention_plan_evicts_oldest_at_one_byte_over_limit() {
        let plan = completed_block_retention_plan(&[(11, 41), (12, 60)], 10, 100);
        assert_eq!(plan.evict_prefix, 1);
        assert_eq!(plan.retained_count, 1);
        assert_eq!(plan.retained_estimated_bytes, 60);
        assert_eq!(plan.byte_budget_evictions, 1);
        assert!(!plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retention_plan_keeps_one_huge_newest_block() {
        let plan = completed_block_retention_plan(&[(99, 101)], 10, 100);
        assert_eq!(plan.evict_prefix, 0);
        assert_eq!(plan.retained_count, 1);
        assert_eq!(plan.retained_estimated_bytes, 101);
        assert!(plan.newest_exceeds_byte_budget);
    }

    #[test]
    fn retention_plan_enforces_count_separately_from_bytes() {
        let plan = completed_block_retention_plan(&[(1, 10), (2, 10), (3, 10)], 2, 100);
        assert_eq!(plan.evict_prefix, 1);
        assert_eq!(plan.retained_count, 2);
        assert_eq!(plan.retained_estimated_bytes, 20);
        assert_eq!(plan.byte_budget_evictions, 0);
    }

    #[test]
    fn retention_plan_treats_addition_overflow_as_over_budget() {
        let plan = completed_block_retention_plan(&[(1, usize::MAX), (2, 1)], 2, usize::MAX);
        assert_eq!(plan.evict_prefix, 1);
        assert_eq!(plan.retained_count, 1);
        assert_eq!(plan.retained_estimated_bytes, 1);
        assert_eq!(plan.byte_budget_evictions, 1);
    }

    #[test]
    fn dynamic_viewport_cap_cannot_outgrow_the_finished_vte_cell_budget() {
        assert_eq!(
            bounded_finished_viewport_rows(MAX_FINISHED_VTE_COLUMNS, 300),
            256,
        );
        assert_eq!(
            bounded_finished_viewport_rows(MAX_FINISHED_VTE_COLUMNS, 4_096),
            256,
        );
        assert_eq!(bounded_finished_viewport_rows(80, 0), 1);
    }

    #[test]
    fn virtualized_height_uses_the_same_bounded_rows_as_the_finished_vte() {
        let mut config = Config::safe_defaults();
        config.finished_block_viewport_rows = 5_000;
        let output = "x\n".repeat(300);
        assert_eq!(
            estimated_finished_block_height_for_text(&config, &output, MAX_FINISHED_VTE_COLUMNS,),
            estimated_finished_block_height(&config, 256),
        );
    }

    #[test]
    fn retained_estimate_charges_optional_display_and_plain_owners() {
        let small = estimated_completed_block_retained_bytes(2, 3, 0, 12, 5, 5, 5, 4, 0);
        let large = estimated_completed_block_retained_bytes(2, 3, 0, 12, 500, 500, 500, 4, 0);
        assert!(large > small);
        assert!(large - small >= 495 * (RAW_OUTPUT_RETAINED_OWNERS + PLAIN_OUTPUT_RETAINED_OWNERS));
    }

    #[test]
    fn an_unreported_status_never_becomes_a_zero() {
        assert_eq!(block_status(Some("make"), None), BlockStatus::Unreported);
        assert_eq!(block_status(Some("make"), Some(0)), BlockStatus::Succeeded);
        // Re-pinned deliberately: Ctrl+C is the user stopping a command, not
        // the command failing, matching forge's Interrupted outcome.
        assert_eq!(
            block_status(Some("make"), Some(130)),
            BlockStatus::Interrupted(130)
        );
        assert_eq!(block_status(None, None), BlockStatus::Background);
        // Background output never was a command, so its absent status is not a
        // "the shell said nothing" case.
        assert_eq!(block_status(Some(" \t"), Some(7)), BlockStatus::Background);

        // A number nobody reported cannot be shown, so no badge is rendered.
        assert_eq!(block_status(Some("make"), None).exit_badge(), None);
        // A 128+n status names what stopped the command, matching ember,
        // forge and frost. `exit:130` alone does not tell a user their command
        // was interrupted; the raw code stays for a script that exits 130.
        assert_eq!(
            block_status(Some("make"), Some(130))
                .exit_badge()
                .as_deref(),
            Some("exit:130 · interrupted")
        );
        assert_eq!(
            block_status(Some("make"), Some(137))
                .exit_badge()
                .as_deref(),
            Some("exit:137 SIGKILL")
        );
        assert!(block_status(Some("make"), Some(137))
            .exit_badge_tooltip()
            .is_some_and(|tooltip| tooltip.contains("SIGKILL")));
        // An ordinary status keeps the bare number and needs no explanation.
        assert_eq!(
            block_status(Some("make"), Some(1)).exit_badge().as_deref(),
            Some("exit:1")
        );
        assert_eq!(
            block_status(Some("make"), Some(1)).exit_badge_tooltip(),
            None
        );
        assert_eq!(block_status(Some("make"), Some(0)).exit_badge(), None);
        // The one state that cannot explain itself gets a tooltip.
        assert!(block_status(Some("make"), None).icon_tooltip().is_some());
        assert!(block_status(Some("make"), Some(0)).icon_tooltip().is_none());
        // Every state uses a theme icon and carries a non-empty accessible
        // name, independently of whichever terminal font the user selected.
        for status in [
            BlockStatus::Background,
            BlockStatus::Succeeded,
            BlockStatus::Failed(1),
            BlockStatus::Interrupted(130),
            BlockStatus::Interrupted(148),
            BlockStatus::Unreported,
        ] {
            let (icon_name, _class, accessible_label) = status.icon();
            assert!(icon_name.ends_with("-symbolic"));
            assert!(!accessible_label.is_empty());
        }
        // And the unreported state is not drawn as either success or failure.
        for reported in [Some(0), Some(1)] {
            assert_ne!(
                block_status(Some("make"), None).stripe_class(),
                block_status(Some("make"), reported).stripe_class()
            );
            assert_ne!(
                block_status(Some("make"), None).icon(),
                block_status(Some("make"), reported).icon()
            );
        }
    }

    #[test]
    fn job_control_stops_are_suspensions_not_failures() {
        for (code, signal) in [
            (147, "SIGSTOP"),
            (148, "SIGTSTP"),
            (149, "SIGTTIN"),
            (150, "SIGTTOU"),
        ] {
            let suspended = block_status(Some("codex"), Some(code));
            assert_eq!(suspended, BlockStatus::Interrupted(code));
            assert!(!block_is_failure("codex", Some(code)));
            assert_eq!(
                suspended.exit_badge().as_deref(),
                Some(format!("exit:{code} · suspended").as_str())
            );
            assert_eq!(
                suspended.exit_badge_tooltip().as_deref(),
                Some(format!("Stopped by {signal} — resume with fg").as_str())
            );
            assert_eq!(suspended.icon().2, "Command suspended");
            assert_eq!(suspended.exit_badge_class(), "block-exit-interrupted");
            assert_ne!(
                suspended.stripe_class(),
                block_status(Some("codex"), Some(1)).stripe_class(),
                "a suspension is not striped like a failure"
            );
        }

        for code in [130, 141, 143] {
            assert_eq!(
                block_status(Some("make"), Some(code)),
                BlockStatus::Interrupted(code)
            );
            assert!(!block_is_failure("make", Some(code)));
            assert!(block_status(Some("make"), Some(code))
                .exit_badge_tooltip()
                .is_some_and(|tip| tip.contains("not a command failure")));
        }
        // A real failure, and a real kill, still are one.
        assert!(block_is_failure("make", Some(1)));
        assert!(block_is_failure("make", Some(137)));
        assert!(!block_is_failure("make", Some(0)));
        assert!(!block_is_failure("make", None));
    }

    #[test]
    fn block_chrome_has_no_private_use_font_icons() {
        for source in [include_str!("blocks.rs"), include_str!("mod.rs")] {
            assert!(source
                .chars()
                .all(|ch| !(0xe000..=0xf8ff).contains(&(ch as u32))));
            for escaped in source.split("\\u{").skip(1) {
                let Some(hex) = escaped.split('}').next() else {
                    continue;
                };
                let Ok(codepoint) = u32::from_str_radix(hex, 16) else {
                    continue;
                };
                assert!(
                    !(0xe000..=0xf8ff).contains(&codepoint),
                    "BMP private-use escape remains in block chrome: {hex}"
                );
            }
        }
    }

    #[test]
    fn markdown_export_says_a_status_was_not_reported() {
        assert!(finished_block(None)
            .to_markdown()
            .contains("**Exit Code:** not reported"));
        assert!(finished_block(Some(2))
            .to_markdown()
            .contains("**Exit Code:** 2"));
    }

    #[test]
    fn block_json_uses_shared_lifecycle_vocabulary_and_background_omits_it() {
        let mut inferred = finished_block(None);
        inferred.completion_provenance = super::CompletionProvenance::BoundaryInferred.into();
        inferred.start_mark_seen = true;
        let json: serde_json::Value = serde_json::from_str(&inferred.to_json()).unwrap();
        assert_eq!(json["completion_provenance"], "boundary_inferred");
        assert_eq!(json["lifecycle_health"], "degraded");

        inferred.cmd.clear();
        let json: serde_json::Value = serde_json::from_str(&inferred.to_json()).unwrap();
        assert!(json.get("completion_provenance").is_none());
        assert!(json.get("start_mark_seen").is_none());
        assert!(json.get("lifecycle_health").is_none());
    }

    #[test]
    fn markdown_export_uses_fences_longer_than_untrusted_content() {
        let mut block = finished_block(Some(0));
        block.prompt = "prompt ``` still prompt".to_owned();
        block.cmd = "printf '```'".to_owned();
        block.output = "ok\n```\n# not document markdown".to_owned();
        let markdown = block.to_markdown();
        assert!(markdown.contains("````text\nprompt ``` still prompt\n````"));
        assert!(markdown.contains("````bash\nprintf '```'\n````"));
        assert!(markdown.contains("````\nok\n```\n# not document markdown\n````"));
    }

    #[test]
    fn bounded_output_retains_exact_tail_under_a_long_stream() {
        const CHUNK: usize = 32 * 1024;
        const LIMIT: usize = 8 * 1024 * 1024;
        const CHUNKS: usize = 3_200; // 100 MiB total
        let mut output = VecDeque::new();
        let mut dropped = false;
        for index in 0..CHUNKS {
            dropped |= append_bounded_output(&mut output, &vec![(index % 251) as u8; CHUNK], LIMIT);
        }
        assert_eq!(output.len(), LIMIT);
        assert!(
            dropped,
            "100 MiB through an 8 MiB bound lost bytes off the front"
        );
        let retained_chunks = LIMIT / CHUNK;
        let contiguous = output.make_contiguous();
        for offset in 0..retained_chunks {
            let expected = ((CHUNKS - retained_chunks + offset) % 251) as u8;
            assert!(contiguous[offset * CHUNK..(offset + 1) * CHUNK]
                .iter()
                .all(|byte| *byte == expected));
        }

        assert!(append_bounded_output(
            &mut output,
            &vec![0x5a; LIMIT + CHUNK],
            LIMIT
        ));
        assert_eq!(output.len(), LIMIT);
        assert!(output.iter().all(|byte| *byte == 0x5a));
    }

    /// The drop marker reports the stream, not the buffer: an append that fits
    /// entirely loses nothing, and an exactly-limit-sized append into an empty
    /// buffer is complete even though it replaces the whole retention window.
    #[test]
    fn bounded_output_reports_only_appends_that_lose_bytes() {
        let mut output = VecDeque::new();
        assert!(!append_bounded_output(&mut output, b"abc", 5));
        assert!(append_bounded_output(&mut output, b"def", 5));
        assert_eq!(output.make_contiguous(), b"bcdef");

        let mut exact = VecDeque::new();
        assert!(!append_bounded_output(&mut exact, b"12345", 5));
        assert!(append_bounded_output(&mut exact, b"67890", 5));

        let mut over = VecDeque::new();
        assert!(append_bounded_output(&mut over, b"123456", 5));

        let mut zero_limit = VecDeque::new();
        assert!(append_bounded_output(&mut zero_limit, b"x", 0));
        assert!(!append_bounded_output(&mut zero_limit, b"", 0));
    }

    #[test]
    fn output_row_count_ignores_one_final_line_ending() {
        assert_eq!(output_row_count("/home/tester\r\n"), 1);
        assert_eq!(output_row_count("a\nb\nc\nd\n"), 4);
    }

    #[test]
    fn output_row_count_ignores_command_enter_line_ending() {
        assert_eq!(output_row_count("\r\na\nb\nc\nd\r\n"), 4);
    }

    #[test]
    fn collapsed_summary_uses_singular_and_plural_line_counts() {
        assert_eq!(
            collapsed_output_summary(1, true, 0),
            "▸ 1 line hidden — show output"
        );
        assert_eq!(
            collapsed_output_summary(42, true, 0),
            "▸ 42 lines hidden — show output"
        );
    }

    #[test]
    fn folded_images_are_not_reported_as_terminal_lines() {
        assert_eq!(
            collapsed_output_summary(1, false, 1),
            "▸ 1 image hidden — show output"
        );
        assert_eq!(
            collapsed_output_summary(1, false, 3),
            "▸ 3 images hidden — show output"
        );
        assert_eq!(
            collapsed_output_summary(42, true, 2),
            "▸ 42 lines · 2 images hidden — show output"
        );
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn repeated_action_feedback_restores_the_original_affordance() {
        gtk::init().expect("gtk init");
        let button = icon_button("edit-copy-symbolic", "Copy output");
        let feedback = ButtonFeedback::new(&button);
        feedback.flash(&button, "emblem-ok-symbolic", "Output copied");
        feedback.flash(&button, "dialog-warning-symbolic", "Try again");
        assert_eq!(button.tooltip_text().as_deref(), Some("Try again"));
        let context = glib::MainContext::default();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1100) {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(button.icon_name().as_deref(), Some("edit-copy-symbolic"));
        assert_eq!(button.tooltip_text().as_deref(), Some("Copy output"));
        assert!(feedback.pending.borrow().is_none());
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn block_actions_keep_keyboard_and_popover_ownership() {
        gtk::init().expect("gtk init");
        let outer = gtk::Box::new(Orientation::Vertical, 0);
        let actions = gtk::Box::new(Orientation::Horizontal, 0);
        for owner in ["block-actions-focused", "block-actions-open"] {
            actions.add_css_class(owner);
            sync_block_actions(&outer, &actions);
            assert!(actions.is_sensitive());
            assert!(actions.can_target());
            assert_eq!(actions.opacity(), 1.0);
            actions.remove_css_class(owner);
        }
        for owner in ["block-hovered", "block-selection-active"] {
            outer.add_css_class(owner);
            sync_block_actions(&outer, &actions);
            assert!(actions.is_sensitive());
            outer.remove_css_class(owner);
        }
        sync_block_actions(&outer, &actions);
        assert!(!actions.is_sensitive());
        assert!(!actions.can_target());
        assert_eq!(actions.opacity(), 0.0);
    }

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn block_context_wraps_separately_and_empty_output_actions_are_disabled() {
        gtk::init().expect("gtk init");
        let card = FinishedBlock::new(
            81,
            "$ ",
            "true",
            None,
            "",
            Some(0),
            &Config::safe_defaults(),
            Some(42),
            Some(1_700_000_000_000),
            Some("/a/very/long/project/path"),
            40,
        );
        reveal_block_actions(&card.action_box, true);
        assert!(!card.copy_output_btn.is_sensitive());
        assert!(!card.collapsed_state.get());
        (card.toggle_collapsed)();
        assert!(!card.collapsed_state.get());
        let context = card.header_row.next_sibling().expect("context row");
        assert!(context.is::<gtk::FlowBox>());
        let context = context
            .downcast::<gtk::FlowBox>()
            .expect("wrapping context");
        assert_eq!(context.selection_mode(), gtk::SelectionMode::None);
        let mut chat_config = Config::safe_defaults();
        chat_config.terminal_mode = crate::config::TerminalMode::Chat;
        let chat = FinishedBlock::new(
            82,
            "$ ",
            "true",
            None,
            "",
            Some(0),
            &chat_config,
            Some(42),
            Some(1_700_000_000_000),
            Some("/a/very/long/project/path"),
            40,
        );
        let mut child = chat.header_row.first_child();
        let row = loop {
            let widget = child.expect("chat context row");
            if widget.has_css_class("chat-context") {
                break widget
                    .downcast::<gtk::Box>()
                    .expect("compact chat metadata");
            }
            child = widget.next_sibling();
        };
        assert!(row.has_css_class("chat-context"));
        assert_eq!(row.spacing(), 6);
        assert!(!row.is_homogeneous());
        let mut item = row.first_child();
        let mut count = 0;
        while let Some(widget) = item {
            assert!(!widget.hexpands(), "metadata must not absorb spare width");
            let label = widget
                .clone()
                .downcast::<gtk::Label>()
                .expect("metadata label");
            assert!(label.is_single_line_mode());
            assert_eq!(label.xalign(), 0.0);
            count += 1;
            item = widget.next_sibling();
        }
        assert!(count >= 3, "folder, timestamp and duration remain visible");
        // Exercise actual GTK allocation, including a narrow split. Spare
        // width must stay after the last chip, not grow the inter-chip gaps.
        for width in [320, 800] {
            let (_, height, _, _) = row.measure(gtk::Orientation::Vertical, width);
            row.allocate(width, height, -1, None);
            let mut item = row.first_child();
            let mut previous_end = None;
            while let Some(widget) = item {
                let bounds = widget
                    .compute_bounds(&row)
                    .expect("metadata child bounds in its row");
                if let Some(end) = previous_end {
                    assert_eq!(bounds.x() - end, 6.0, "fixed metadata gap at {width}px");
                }
                assert!(bounds.x() + bounds.width() <= width as f32);
                previous_end = Some(bounds.x() + bounds.width());
                item = widget.next_sibling();
            }
        }
        let mut child = card.header_row.first_child();
        while let Some(widget) = child {
            assert!(!widget.has_css_class("block-chip"));
            child = widget.next_sibling();
        }
        let more = card.action_box.last_child().expect("overflow");
        let more = more
            .downcast::<gtk::Button>()
            .expect("block actions button");
        assert!(more.action_name().is_none());
        assert!(!more.is_sensitive(), "an unbound card cannot open a menu");
        assert_eq!(more.tooltip_text().as_deref(), Some("Block actions"));
        assert!(card.details_btn.is_sensitive());
        assert!(
            !card.filter_btn.is_sensitive(),
            "empty output has no filter action"
        );
        let collapse = card.header_row.last_child().expect("fold button");
        let collapse = collapse.downcast::<gtk::Button>().expect("fold button");
        assert!(!collapse.gets_focus_on_click());
        assert!(!collapse.is_sensitive());
    }

    #[test]
    fn output_row_count_preserves_intentional_blank_lines_before_final_ending() {
        assert_eq!(output_row_count("a\n\n"), 2);
    }

    #[test]
    fn visual_row_count_wraps_wide_glyphs_before_the_last_cell() {
        assert_eq!(output_visual_row_count(&"界".repeat(401), 81), 11);
        assert_eq!(output_visual_row_count("界界界", 3), 3);
        assert_eq!(output_visual_row_count("a界界", 2), 3);
        assert_eq!(output_visual_row_count("界界界", 4), 2);
        assert_eq!(output_visual_row_count("abc界", 4), 2);
        assert_eq!(output_visual_row_count("界\u{301}界\u{200d}界", 3), 3);
        assert_eq!(output_visual_row_count("🙂🙂🙂", 3), 3);
    }

    #[test]
    fn visual_row_count_preserves_control_and_degenerate_boundaries() {
        for cols in [1, 2, 3, 4, 81] {
            let plain = "界界界\n界界界";
            assert_eq!(
                output_visual_row_count(plain, cols),
                output_visual_row_count(&format!("\x1b[32m{plain}\x1b[0m"), cols),
            );
        }
        assert_eq!(output_visual_row_count("old\r\x1b[K界界界\r\n", 3), 3);
        assert_eq!(output_visual_row_count("abc\u{301}", 3), 1);
        assert_eq!(output_visual_row_count("\u{301}\u{200d}\0", 3), 1);
        assert_eq!(output_visual_row_count("界\n界\n", 3), 2);
        assert_eq!(output_visual_row_count("a\tb", 4), 1);
        assert_eq!(output_visual_row_count("界界", 1), 4);
        assert_eq!(output_visual_row_count("界界", 0), 4);
        assert_eq!(output_visual_row_count("", 3), 1);
    }

    #[test]
    fn visual_row_count_tabs_stop_at_the_margin_without_wrapping() {
        for (text, cols, expected) in [
            ("界界界\t", 3, 3),
            ("abc\t", 3, 1),
            ("abcd\tX", 4, 2),
            ("abc\tX", 4, 1),
            ("abc\t界", 3, 2),
            ("abc\t\u{301}", 3, 1),
            ("\t\t\t", 3, 1),
            ("\t界", 3, 2),
            ("\t界", 4, 2),
            ("a\tb", 4, 1),
            ("a\tb", 8, 1),
            ("a\tb", 9, 1),
            ("a\tb界", 9, 2),
            ("a\tb\n界界界\t", 3, 4),
            ("old\r\x1b[Ka\tb\r\n", 4, 1),
        ] {
            assert_eq!(
                output_visual_row_count(text, cols),
                expected,
                "{text:?} at {cols} columns"
            );
        }
        // The single-column fallback remains deliberately conservative.
        assert_eq!(output_visual_row_count("a\tb", 1), 9);
    }

    #[test]
    fn visual_row_count_short_line_byte_bound_covers_unicode_width() {
        use unicode_width::UnicodeWidthChar;

        for ch in (0..=0x10ffff).filter_map(char::from_u32) {
            assert!(
                UnicodeWidthChar::width(ch).unwrap_or(0) <= ch.len_utf8(),
                "terminal width exceeds UTF-8 length for {ch:?}"
            );
        }
        assert_eq!(output_visual_row_count("aα界🙂", 10), 1);
        assert_eq!(output_visual_row_count("ab cd ef", 4), 2);
        assert_eq!(output_visual_row_count("ab cd ef!", 4), 3);
    }

    #[test]
    fn visual_row_count_includes_terminal_wrapping() {
        assert_eq!(output_visual_row_count("123456789\nabc", 4), 4);
        assert_eq!(output_visual_row_count("界界界", 4), 2);
        assert_eq!(output_visual_row_count(&"x".repeat(1000), 80), 13);
    }

    #[test]
    fn render_cols_follow_a_pane_narrower_than_the_recorded_width() {
        assert_eq!(clamp_render_cols(46, 31 * 10, 10), 31);
        assert_eq!(clamp_render_cols(46, 80 * 10, 10), 46);
        assert_eq!(clamp_render_cols(46, 46 * 10, 10), 46);
        assert_eq!(clamp_render_cols(46, 0, 10), 46);
        assert_eq!(clamp_render_cols(46, 310, 0), 46);
        assert_eq!(clamp_render_cols(46, 5, 10), 2);
    }

    #[test]
    fn narrow_pane_wraps_wide_glyph_rows_like_vte() {
        let line = "已最新已最新已最新已";
        assert_eq!(output_visual_row_count(line, 31), 1);
        assert_eq!(output_visual_row_count(line, 12), 2);
        assert_eq!(output_visual_row_count(line, 4), 5);
    }

    #[test]
    fn narrowed_render_cols_grow_the_height_row_count() {
        let line = "x".repeat(40);
        let recorded = 46;
        let clamped = clamp_render_cols(recorded, 31 * 10, 10);
        assert_eq!(output_visual_row_count(&line, recorded), 1);
        assert_eq!(output_visual_row_count(&line, clamped), 2);
    }

    #[test]
    fn visual_row_count_ignores_ansi_and_overwritten_progress_rows() {
        let apt_like = concat!(
            "\r0% [Working]",
            "\r\x1b[K\x1b[32mHit:1 repo\x1b[0m\r\n",
            "\r50% [Working]",
            "\r\x1b[KDone\r\n",
        );
        assert_eq!(output_visual_row_count(apt_like, 20), 2);
    }

    #[test]
    fn plain_visual_row_fast_path_matches_control_replay() {
        for text in [
            "plain output\nsecond line\n",
            "tabs\tand wide 界🙂 glyphs\n",
            "combining e\u{301} and nul \0 stay byte-identical\n",
        ] {
            assert!(memchr::memchr3(0x1b, b'\r', b'\x08', text.as_bytes()).is_none());
            let forced_replay = format!("\x1b[0m{text}");
            for cols in [4, 31, 80] {
                assert_eq!(
                    output_visual_row_count(text, cols),
                    output_visual_row_count(&forced_replay, cols),
                );
            }
        }
    }

    #[test]
    fn visual_row_cache_hits_same_key_and_refreshes_generation_or_columns() {
        let text = "123456789\n界界界";
        let cache = Cell::new(Some(OutputVisualRowsCacheEntry {
            effective_cols: 4,
            displayed_generation: 7,
            rows: 6,
        }));
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));

        assert_eq!(cached_output_visual_row_count(&cache, text, 4, 7), 6);
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| assert_eq!(calls.get(), 0));

        let generation_rows = cached_output_visual_row_count(&cache, text, 4, 8);
        assert_eq!(generation_rows, output_visual_row_count(text, 4));
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| calls.set(0));
        assert_eq!(
            cached_output_visual_row_count(&cache, "ignored on a cache hit", 4, 8),
            generation_rows,
        );
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| assert_eq!(calls.get(), 0));

        let narrower_rows = cached_output_visual_row_count(&cache, text, 2, 8);
        assert!(narrower_rows > generation_rows);
        OUTPUT_VISUAL_ROW_COUNT_CALLS.with(|calls| assert_eq!(calls.get(), 1));
    }

    #[test]
    fn displayed_generation_wrap_invalidates_generation_zero_cache_entry() {
        let generation = Cell::new(u64::MAX);
        let cache = Cell::new(Some(OutputVisualRowsCacheEntry {
            effective_cols: 2,
            displayed_generation: 0,
            rows: 999,
        }));

        let wrapped = advance_displayed_generation(&generation, &cache);
        assert_eq!(wrapped, 0);
        assert_eq!(cache.get(), None);
        assert_eq!(
            cached_output_visual_row_count(&cache, "abcd", 2, wrapped),
            2
        );
    }

    /// Run with:
    /// `cargo test --release finished_output_visual_rows_cache_microbenchmark -- --ignored --nocapture`
    #[test]
    #[ignore = "manual microbenchmark"]
    fn finished_output_visual_rows_cache_microbenchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        const REMAPS: usize = 100;
        const PATTERN: &str = "plain terminal output with wide 界 glyphs and tabs\t0123456789\n";

        for target_bytes in [1usize << 20, 8usize << 20] {
            let text = PATTERN.repeat(target_bytes.div_ceil(PATTERN.len()));
            let generation = 19;
            let cols = 80;
            let initial_rows = output_visual_row_count(&text, cols);
            let cache = Cell::new(None);

            reset_visual_row_cache_counters();
            let misses_started = Instant::now();
            for _ in 0..REMAPS {
                cache.set(None);
                black_box(cached_output_visual_row_count(
                    black_box(&cache),
                    black_box(&text),
                    black_box(cols),
                    black_box(generation),
                ));
            }
            let misses = misses_started.elapsed();
            assert_eq!(visual_row_cache_counters(), (0, REMAPS));

            cache.set(Some(OutputVisualRowsCacheEntry {
                effective_cols: cols,
                displayed_generation: generation,
                rows: initial_rows,
            }));
            reset_visual_row_cache_counters();
            let hits_started = Instant::now();
            for _ in 0..REMAPS {
                black_box(cached_output_visual_row_count(
                    black_box(&cache),
                    black_box(&text),
                    black_box(cols),
                    black_box(generation),
                ));
            }
            let hits = hits_started.elapsed();
            assert_eq!(visual_row_cache_counters(), (REMAPS, 0));

            eprintln!(
                "finished-output remap {} MiB x {REMAPS}: first-miss={misses:?}, repeated-hit={hits:?}, speedup={:.1}x",
                target_bytes >> 20,
                misses.as_secs_f64() / hits.as_secs_f64(),
            );
        }
    }

    #[test]
    fn every_snapshot_feed_carries_its_own_reset() {
        // The reset must ride in the byte stream, not be a separate reset() call:
        // VTE parses feeds asynchronously, so an immediate reset cannot drop an
        // earlier render's queued bytes and the two feeds get parsed back to back.
        let payload = snapshot_payload(b"listing");
        assert!(payload.starts_with(b"\x1bc"));
        assert_eq!(&payload[2..], b"listing");
    }

    #[test]
    fn pending_render_revision_tracks_only_queued_feeds() {
        let first = super::output_render_stamp(80, 3, 3, 0);
        let second = super::output_render_stamp(66, 3, 3, 0);
        let state = super::RenderStampState::new(first);
        assert_eq!(state.pending_revision(), None);
        state.set(first);
        assert_eq!(state.pending_revision(), None);
        state.mark_feed_pending();
        assert_eq!(state.pending_revision(), Some(1));
        assert_eq!(state.replace(first), first);
        assert_eq!(state.pending_revision(), Some(1));

        // Re-windowing does not claim a feed or erase one already in the queue.
        assert_eq!(state.replace(second), first);
        assert_eq!(state.pending_revision(), Some(1));
        state.mark_feed_pending();
        assert_eq!(state.pending_revision(), Some(2));
        state.acknowledge_contents_changed();
        assert_eq!(state.pending_revision(), None);
        assert_eq!(state.revision(), 2);
    }

    #[test]
    fn render_revision_distinguishes_refeeds_and_stamp_aba() {
        let first = super::output_render_stamp(80, 3, 3, 0);
        let second = super::output_render_stamp(66, 3, 3, 0);
        let state = super::RenderStampState::new(first);
        assert_eq!(state.get(), first);
        assert_eq!(state.revision(), 0);

        // An unchanged map/refit probe is not another render.
        assert_eq!(state.replace(first), first);
        assert_eq!(state.revision(), 0);

        // Explicit re-feeds invalidate outstanding work even at the same stamp.
        state.set(first);
        assert_eq!(state.get(), first);
        assert_eq!(state.revision(), 1);

        assert_eq!(state.replace(second), first);
        assert_eq!(state.revision(), 2);
        assert_eq!(state.replace(first), second);
        assert_eq!(state.get(), first);
        assert_eq!(state.revision(), 3);
        assert_eq!(state.replace(first), first);
        assert_eq!(state.revision(), 3);
    }

    #[test]
    fn a_cap_that_does_not_change_the_rows_on_screen_keeps_the_same_render() {
        // The regression that doubled `ls` output: a block is rendered on map
        // against the configured viewport cap, then the layout's first fitted pass
        // hands it a much smaller cap in the same main-loop iteration. A 3-row
        // result shows the same 3 rows either way, so it must not be re-fed.
        assert_eq!(
            output_render_stamp(137, 3, 24, 0),
            output_render_stamp(137, 3, 3, 0)
        );
    }

    #[test]
    fn a_render_that_would_look_different_is_not_skipped() {
        let base = output_render_stamp(137, 40, 24, 0);
        // Narrower pane: same text wraps into more rows.
        assert_ne!(base, output_render_stamp(135, 40, 24, 0));
        // A cap that clips more of the output.
        assert_ne!(base, output_render_stamp(137, 40, 12, 0));
        // Expanded past the content: all 40 rows on screen, and no longer clipped.
        assert_ne!(base, output_render_stamp(137, 40, 200, 0));
        // New filter text.
        assert_ne!(base, output_render_stamp(137, 40, 24, 1));
    }

    #[test]
    fn only_a_content_change_earns_a_re_feed() {
        let base = output_render_stamp(137, 40, 24, 0);
        // Cap moved: for a long block this changes the stamp (the visible rows
        // ARE the cap), but the ring already holds the right bytes.
        assert!(!stamp_change_needs_refeed(
            base,
            output_render_stamp(137, 40, 12, 0)
        ));
        // Expanded past the content: still only a window change.
        assert!(!stamp_change_needs_refeed(
            base,
            output_render_stamp(137, 40, 200, 0)
        ));
        // Different wrap width: the ring's line breaks are wrong.
        assert!(stamp_change_needs_refeed(
            base,
            output_render_stamp(135, 40, 24, 0)
        ));
        // Different displayed text (a filter was applied).
        assert!(stamp_change_needs_refeed(
            base,
            output_render_stamp(137, 40, 24, 1)
        ));
        // The construction-time zero stamp always feeds.
        assert!(stamp_change_needs_refeed((0, 0, false, 0), base));
    }

    #[test]
    fn snapshot_rows_stay_within_the_cap_the_layout_gave_the_block() {
        assert_eq!(snapshot_visible_rows(3, 24), 3);
        assert_eq!(snapshot_visible_rows(40, 24), 24);
        assert_eq!(snapshot_visible_rows(0, 24), 1);
        assert_eq!(snapshot_visible_rows(5, 0), 1);
    }

    #[test]
    fn long_output_rows_fill_the_viewport_minus_a_constant_reserve() {
        let reserve = super::super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS;
        assert_eq!(
            fitted_output_rows_for_viewport(Some(40), 24, 500),
            40 - reserve
        );
        // Never below three rows, however cramped the pane.
        assert_eq!(fitted_output_rows_for_viewport(Some(4), 24, 500), 3);
        // Short output is its own cap.
        assert_eq!(fitted_output_rows_for_viewport(Some(40), 24, 12), 12);
        // No pane yet: fall back to the block's configured rows.
        assert_eq!(fitted_output_rows_for_viewport(None, 24, 500), 24);
    }

    /// A capped block always leaves room for the live input cell's minimum, so
    /// the layout never has to claw rows back from the history once a command
    /// starts — the re-fit that made the whole history blink twice per command.
    #[test]
    fn block_cap_always_leaves_room_for_the_minimum_input_cell() {
        for viewport in [12_i64, 24, 40, 80, 200] {
            let cap = fitted_output_rows_for_viewport(Some(viewport), 24, 10_000);
            assert!(
                cap + super::super::MIN_INPUT_ROWS as i64 <= viewport,
                "cap {cap} leaves no room for the input cell in a {viewport}-row pane"
            );
        }
    }

    #[test]
    fn inner_scroll_consumes_until_its_boundary() {
        assert_eq!(scroll_target(50.0, 0.0, 100.0, 20.0, 1.0, 1.0), Some(52.0));
        assert_eq!(scroll_target(80.0, 0.0, 100.0, 20.0, 1.0, 1.0), None);
        assert_eq!(scroll_target(80.0, 0.0, 100.0, 20.0, 1.0, -1.0), Some(78.0));
    }

    #[test]
    fn command_highlight_preserves_original_text() {
        let cmd = "git commit -m \"hello 世界\" && echo $HOME | wc -l";
        assert_eq!(strip_ansi(&highlight_command_to_ansi(cmd)), cmd);
    }

    #[test]
    fn terminalize_command_line_breaks_return_to_the_command_column() {
        assert_eq!(
            terminalize_line_breaks(b"cd /tmp\npython3 demo.py"),
            b"cd /tmp\r\npython3 demo.py"
        );
        // Preserve already-terminalized streams; ANSI formatting must not
        // disturb the newline conversion either.
        assert_eq!(
            terminalize_line_breaks(b"\x1b[36mrun\x1b[0m\r\nnext"),
            b"\x1b[36mrun\x1b[0m\r\nnext"
        );
    }

    #[test]
    fn filter_output_lines_matches_case_insensitively_without_regex() {
        assert_eq!(
            filter_output_lines("alpha\nBeta\ngamma", "BETA", false, false, false, 0).as_deref(),
            Some("Beta")
        );
    }

    #[test]
    fn filter_output_override_matches_legacy_line_and_newline_semantics() {
        let transcripts = [
            "",
            "alpha",
            "alpha\n",
            "\n",
            "alpha\nBeta\ngamma",
            "alpha\n\nBeta\n",
            "alpha\r\nBeta\r\ngamma\r\n",
            "bare\rcarriage\nwide 界\nALPHA",
        ];
        let cases = [
            ("", false, false, false, 0),
            ("alpha", false, true, false, 0),
            ("ALPHA", false, false, false, 0),
            ("nomatch", false, false, false, 0),
            ("a", false, false, true, 1),
            ("^.*$", true, true, false, 0),
            ("Beta", true, true, false, 9),
            ("[", true, false, false, 0),
        ];

        for full in transcripts {
            for (query, use_regex, case_sensitive, invert, context) in cases {
                let legacy = legacy_filter_output_lines(
                    full,
                    query,
                    use_regex,
                    case_sensitive,
                    invert,
                    context,
                );
                let filtered =
                    filter_output_lines(full, query, use_regex, case_sensitive, invert, context);
                assert_eq!(
                    filtered.as_deref().unwrap_or(full),
                    legacy,
                    "full={full:?}, query={query:?}, regex={use_regex}, case={case_sensitive}, invert={invert}, context={context}",
                );
            }
        }
    }

    #[test]
    fn filter_output_borrows_full_when_override_is_unnecessary() {
        let full = "alpha\nBeta\ngamma";
        assert_eq!(filter_output_lines(full, "", false, false, false, 0), None);
        assert_eq!(filter_output_lines(full, "[", true, false, false, 0), None);
        assert_eq!(filter_output_lines(full, ".*", true, true, false, 9), None,);
        // Legacy `lines().join("\n")` removes the final LF and normalizes
        // CRLF, so these still require an override even when every line is kept.
        assert_eq!(
            filter_output_lines("alpha\n", ".*", true, true, false, 9).as_deref(),
            Some("alpha"),
        );
        assert_eq!(
            filter_output_lines("alpha\r\nBeta", ".*", true, true, false, 9).as_deref(),
            Some("alpha\nBeta"),
        );
    }

    /// Run with:
    /// `cargo test --release finished_output_filter_microbenchmark -- --ignored --nocapture`
    #[test]
    #[ignore = "manual microbenchmark"]
    fn finished_output_filter_microbenchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        const BYPASS_RUNS: usize = 100;
        const FILTER_RUNS: usize = 20;
        const PATTERN: &str = "keep alpha wide 界 payload\ndrop beta ordinary payload\ndrop gamma context payload\ndrop delta payload\n";

        for target_bytes in [1usize << 20, 8usize << 20] {
            let full = PATTERN.repeat(target_bytes.div_ceil(PATTERN.len()));

            let legacy_bypass_started = Instant::now();
            for _ in 0..BYPASS_RUNS {
                black_box(legacy_filter_output_lines(
                    black_box(&full),
                    "",
                    false,
                    false,
                    false,
                    0,
                ));
            }
            let legacy_bypass = legacy_bypass_started.elapsed();
            let borrowed_bypass_started = Instant::now();
            for _ in 0..BYPASS_RUNS {
                black_box(filter_output_lines(
                    black_box(&full),
                    "",
                    false,
                    false,
                    false,
                    0,
                ));
            }
            let borrowed_bypass = borrowed_bypass_started.elapsed();

            let expected = legacy_filter_output_lines(&full, "keep", false, true, false, 1);
            assert_eq!(
                filter_output_lines(&full, "keep", false, true, false, 1).as_deref(),
                Some(expected.as_str()),
            );
            let legacy_filter_started = Instant::now();
            for _ in 0..FILTER_RUNS {
                black_box(legacy_filter_output_lines(
                    black_box(&full),
                    "keep",
                    false,
                    true,
                    false,
                    1,
                ));
            }
            let legacy_filter = legacy_filter_started.elapsed();
            let single_build_started = Instant::now();
            for _ in 0..FILTER_RUNS {
                black_box(filter_output_lines(
                    black_box(&full),
                    "keep",
                    false,
                    true,
                    false,
                    1,
                ));
            }
            let single_build = single_build_started.elapsed();

            eprintln!(
                "finished-filter {} MiB: bypass x{BYPASS_RUNS} clone={legacy_bypass:?} borrow={borrowed_bypass:?} ({:.1}x); active x{FILTER_RUNS} legacy={legacy_filter:?} single-build={single_build:?} ({:.2}x)",
                target_bytes >> 20,
                legacy_bypass.as_secs_f64() / borrowed_bypass.as_secs_f64(),
                legacy_filter.as_secs_f64() / single_build.as_secs_f64(),
            );
        }
    }

    #[test]
    fn block_edge_target_uses_absolute_canvas_coordinates() {
        assert_eq!(
            block_edge_scroll_target(300.0, 50.0, 800.0, 200.0, 0.0, 2000.0, false),
            350.0
        );
        assert_eq!(
            block_edge_scroll_target(300.0, 50.0, 800.0, 200.0, 0.0, 2000.0, true),
            950.0
        );
        assert_eq!(
            block_edge_scroll_target(1500.0, 100.0, 800.0, 200.0, 0.0, 1800.0, true),
            1600.0
        );
    }

    #[test]
    fn alt_screen_exit_never_restores_stale_organism_visibility() {
        let entered = live_organism_alt_transition(true, true);
        assert_eq!(entered, (false, true));
        assert!(!live_organism_is_visible(entered.0, entered.1));

        let exited = live_organism_alt_transition(entered.0, false);
        assert_eq!(exited, (false, false));
        assert!(!live_organism_is_visible(exited.0, exited.1));
        assert!(live_organism_is_visible(true, exited.1));
    }
}

pub(crate) fn estimated_cell_height_px(config: &Config) -> i32 {
    let parts: Vec<&str> = config.font_desc.split_whitespace().collect();
    let base_size = parts
        .last()
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(14.0);
    (base_size
        * config.default_font_scale
        * (96.0 / 72.0)
        * 1.2
        * super::alt_screen::BLOCK_CELL_HEIGHT_SCALE)
        .ceil()
        .max(1.0) as i32
}

// Non-terminal vertical chrome in a finished card. Roomy cards spend 30px in
// margins/header/border/padding. Compact removes 2px of outer margins, 4px of
// header margins and 3px of bottom CSS padding, for an exact 9px reduction.
const FINISHED_CARD_ROOMY_VCHROME_PX: i32 = 30;
const FINISHED_CARD_COMPACT_VCHROME_PX: i32 = 21;
// Capsule/result spacing plus the native 16px Shell role line. Added once
// in initial estimates and viewport refits; density retains its old delta.
const CHAT_CARD_EXTRA_VCHROME_PX: i32 = 66;

const fn finished_card_vchrome_px(compact: bool) -> i32 {
    if compact {
        FINISHED_CARD_COMPACT_VCHROME_PX
    } else {
        FINISHED_CARD_ROOMY_VCHROME_PX
    }
}

pub(crate) fn estimated_finished_block_height(config: &Config, output_rows: i64) -> i32 {
    let cell = estimated_cell_height_px(config);
    if config.terminal_mode == crate::config::TerminalMode::Block {
        return super::block_reference::estimated_height(cell, 1, output_rows);
    }
    // Chat combines context/status; its separate 16px role is pixel chrome.
    // Block keeps separate command/context logical rows.
    let rows = output_rows.clamp(1, i32::MAX as i64) as i32;
    let header_and_command = if config.terminal_mode == crate::config::TerminalMode::Chat {
        2
    } else {
        3
    };
    rows.saturating_add(header_and_command)
        .saturating_mul(cell)
        .saturating_add(finished_card_vchrome_px(config.block_compact))
        .saturating_add(
            if config.terminal_mode == crate::config::TerminalMode::Chat {
                CHAT_CARD_EXTRA_VCHROME_PX
            } else {
                0
            },
        )
}

/// Refit metadata uses the card's current density, just like its initial
/// estimate and parked placeholder. A resize must not restore roomy chrome
/// to the document index while the card is still compact.
fn finished_card_refit_height(rows: i64, cell_height: i32, compact: bool) -> i32 {
    (rows.clamp(1, i32::MAX as i64) as i32)
        .saturating_mul(cell_height)
        .saturating_add(finished_card_vchrome_px(compact))
}

pub(super) fn finished_output_display_size(cols: i64) -> (u16, u16) {
    // The card historically uses Core's 24-row default replay.
    (cols.clamp(1, MAX_FINISHED_VTE_COLUMNS) as u16, 24)
}

/// Values `finalize_block` already derived from the very bytes it is about to
/// hand to [`FinishedBlock::new_with_pool`].
///
/// Both of these are pure functions of `(output, cols)` and both are expensive:
/// the row count is a unicode-width walk (plus a `strip_ansi` replay when the
/// text still has escapes in it) and the retention estimate folds every byte.
/// Recomputing them inside the constructor walked a 1.3 MB transcript a second
/// and third time for numbers the caller was already holding. `None` keeps the
/// old self-sufficient behavior for restore paths and tests.
#[derive(Default)]
pub(crate) struct FinishedBlockPrecomputed {
    pub(super) finished_document: Option<Arc<FinishedDocument>>,
    // A clipped projection is only used for display.
    pub(super) clipped_output: Option<FinishedOutputProjection>,
    #[cfg(anvil_shared_terminal)]
    pub(crate) document_command: bool,
    #[cfg(anvil_shared_terminal)]
    pub(crate) document_output: bool,
    #[cfg(anvil_shared_terminal)]
    document_background: Option<RGBA>,
    pub(crate) output_preview: Option<String>,
    pub(crate) output_rows: Option<i64>,
    pub(crate) retained_bytes: Option<usize>,
}

impl FinishedBlockPrecomputed {
    pub(super) fn documents(config: &Config, background: Option<RGBA>) -> Self {
        #[cfg(not(anvil_shared_terminal))]
        let _ = (config, background);
        #[cfg(anvil_shared_terminal)]
        let foreground_documents = matches!(
            config.terminal_mode,
            crate::config::TerminalMode::Block | crate::config::TerminalMode::Chat
        ) && std::env::var_os("JTERM_SHARED_FINISHED_COMMANDS")
            .is_none_or(|value| value == "1");
        Self {
            #[cfg(anvil_shared_terminal)]
            document_command: foreground_documents,
            #[cfg(anvil_shared_terminal)]
            document_output: std::env::var_os("JTERM_SHARED_FINISHED_OUTPUT")
                .is_none_or(|value| value == "1"),
            #[cfg(anvil_shared_terminal)]
            document_background: background,
            ..Self::default()
        }
    }
}

/// Height metadata used by block virtualization must use visual terminal rows,
/// not logical newlines. A stack trace can contain one type-name line that wraps
/// thousands of times; underestimating it makes the virtualizer hide the block
/// while a large part of it is still on screen, exposing a black empty canvas.
pub(crate) fn estimated_finished_block_height_for_text(
    config: &Config,
    output: &str,
    cols: i64,
) -> i32 {
    if config.terminal_mode == crate::config::TerminalMode::Block && output.trim().is_empty() {
        return estimated_finished_block_height(config, 0);
    }
    estimated_finished_block_height_for_rows(config, output_visual_row_count(output, cols), cols)
}

/// The same estimate from a row count the caller already holds.
///
/// `output_visual_row_count` is a per-character unicode-width walk over the
/// whole transcript, preceded by a full `strip_ansi` whenever the text still
/// carries escapes. `finalize_block` needs that count anyway to build the card,
/// so it derives it once and threads it through here instead of paying for a
/// second identical walk on the way to the same number.
pub(crate) fn estimated_finished_block_height_for_rows(
    config: &Config,
    output_rows: i64,
    cols: i64,
) -> i32 {
    if config.terminal_mode == crate::config::TerminalMode::Block && output_rows <= 0 {
        return estimated_finished_block_height(config, 0);
    }
    let requested_rows = output_rows
        .min(config.finished_block_viewport_rows as i64)
        .max(1);
    let visible_rows = bounded_finished_viewport_rows(cols, requested_rows);
    estimated_finished_block_height(config, visible_rows)
}

fn set_output_action_label(button: &gtk::Button, label: &str) {
    button.set_label(label);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
}

/// Stable per-action baseline and one cancellable feedback timer. Repeated
/// clicks must never adopt a transient success/refusal as the permanent label.
struct ButtonFeedback {
    icon: Option<glib::GString>,
    tooltip: Option<glib::GString>,
    pending: RefCell<Option<glib::SourceId>>,
}

impl ButtonFeedback {
    fn new(button: &gtk::Button) -> Rc<Self> {
        Rc::new(Self {
            icon: button.icon_name(),
            tooltip: button.tooltip_text(),
            pending: RefCell::new(None),
        })
    }

    fn flash(self: &Rc<Self>, button: &gtk::Button, icon: &str, label: &str) {
        if let Some(pending) = self.pending.borrow_mut().take() {
            pending.remove();
        }
        set_icon_button(button, icon, label);
        let button = button.downgrade();
        let state = self.clone();
        let pending = glib::timeout_add_local_once(Duration::from_millis(900), move || {
            state.pending.borrow_mut().take();
            if let Some(button) = button.upgrade() {
                if let Some(icon) = state.icon.as_deref() {
                    button.set_icon_name(icon);
                }
                button.set_tooltip_text(state.tooltip.as_deref());
                if let Some(label) = state.tooltip.as_deref() {
                    button.update_property(&[gtk::accessible::Property::Label(label)]);
                }
            }
        });
        *self.pending.borrow_mut() = Some(pending);
    }
}

/// Feed one snapshot into a read-only finished VTE so the render is atomic with
/// respect to VTE's parse queue.
///
/// `Terminal::feed` only *queues* bytes; VTE parses them from its own main-loop
/// source. An immediate `reset()` therefore cannot drop what an earlier render
/// already queued, so two renders in the same main-loop iteration were parsed
/// back to back and the block showed its output twice — the doubled `ls` listing
/// this fixes. RIS (`ESC c`) travels *with* these bytes, so it clears whatever is
/// still queued ahead of them, in order, whether or not VTE has caught up yet.
/// Outer margins and density class of a finished card.
///
/// Construction and the live setter share this so a pane cannot end up with
/// half its cards at one density and half at the other; the CSS side of the
/// same switch keys off the `block-compact` class set here.
fn apply_card_density(outer: &gtk::Box, compact: bool) {
    if compact {
        outer.add_css_class("block-compact");
        outer.set_margin_top(1);
        outer.set_margin_bottom(1);
        outer.set_margin_start(4);
        outer.set_margin_end(4);
    } else {
        outer.remove_css_class("block-compact");
        // Match the native renderers: two 2px edges form a 4px seam.
        outer.set_margin_top(2);
        outer.set_margin_bottom(2);
        outer.set_margin_start(8);
        outer.set_margin_end(8);
    }
}

/// Header-strip margins for the same two densities. See [`apply_card_density`].
fn apply_header_density(header_row: &gtk::Box, compact: bool) {
    if compact {
        header_row.set_margin_start(8);
        header_row.set_margin_end(6);
        header_row.set_margin_top(3);
        header_row.set_margin_bottom(1);
    } else {
        header_row.set_margin_start(12);
        header_row.set_margin_end(8);
        header_row.set_margin_top(6);
        header_row.set_margin_bottom(2);
    }
}

fn apply_review_body_density(body: &gtk::Widget, compact: bool) {
    let side = if compact { 8 } else { 12 };
    body.set_margin_start(side);
    body.set_margin_end(side);
    body.set_margin_top(2);
    body.set_margin_bottom(if compact { 7 } else { 11 });
}

fn apply_agent_body_density(body: &gtk::Widget, compact: bool) {
    let side = if compact { 8 } else { 12 };
    body.set_margin_start(side);
    body.set_margin_end(side);
    body.set_margin_top(2);
    body.set_margin_bottom(if compact { 6 } else { 10 });
}

/// Update an already-mounted correction, suggestion, Agent or integration
/// notice without depending on which subsystem built it. These transient
/// assistant cards are not [`FinishedBlock`]s, but their stable CSS roles are
/// enough to update the imperative outer/header/body margins in place.
pub(crate) fn apply_inline_assistant_density(root: &gtk::Widget, compact: bool) -> bool {
    if !root.has_css_class("block-assistant") {
        return false;
    }
    let Ok(outer) = root.clone().downcast::<gtk::Box>() else {
        return false;
    };
    apply_card_density(&outer, compact);

    // Hand-built suggestion and Agent-session bodies predate the shared body
    // roles. They are the sole non-header Box directly below their roots.
    if outer.has_css_class("command-suggestion") || outer.has_css_class("block-agent") {
        let mut child = outer.first_child();
        while let Some(widget) = child {
            let next = widget.next_sibling();
            if !widget.has_css_class("block-header") && widget.is::<gtk::Box>() {
                if outer.has_css_class("command-suggestion") {
                    apply_review_body_density(&widget, compact);
                } else {
                    apply_agent_body_density(&widget, compact);
                }
            }
            child = next;
        }
    }

    fn walk(widget: &gtk::Widget, compact: bool) {
        if widget.has_css_class("block-header") || widget.has_css_class("command-review-header") {
            if let Some(header) = widget.downcast_ref::<gtk::Box>() {
                apply_header_density(header, compact);
            }
        }
        if widget.has_css_class("command-review-body") {
            apply_review_body_density(widget, compact);
        } else if widget.has_css_class("agent-msg-body") {
            apply_agent_body_density(widget, compact);
        }

        let mut child = widget.first_child();
        while let Some(current) = child {
            let next = current.next_sibling();
            walk(&current, compact);
            child = next;
        }
    }
    walk(root, compact);
    true
}

/// Keep finished-card widgets, fixed virtualization placeholders and their
/// parallel metadata document on one density in one indexed pass. A zero
/// metadata height means the card is filtered out of the document; its private
/// placeholder still changes density for a later reveal, but zero must remain
/// zero while it is absent.
pub(crate) fn apply_finished_card_density(
    finished: &[FinishedBlock],
    block_data: &mut VecDeque<BlockData>,
    compact: bool,
) {
    debug_assert_eq!(finished.len(), block_data.len());
    for (card, data) in finished.iter().zip(block_data.iter_mut()) {
        let height = card.set_compact(compact);
        if data.estimated_height != 0 {
            data.estimated_height = height;
        }
    }
}

#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn feed_snapshot_bytes(vte: &vte4::Terminal, bytes: &[u8]) {
    vte.feed(&snapshot_payload(bytes));
    // RIS and captured command bytes may both show a cursor. Every caller
    // renders a finished, read-only snapshot, so none owns a visible caret.
    vte.feed(b"\x1b[?25l");
}

/// In-stream terminal reset carried at the head of every snapshot feed.
const SNAPSHOT_RESET: &[u8] = b"\x1bc";

fn snapshot_payload(bytes: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(bytes.len() + SNAPSHOT_RESET.len());
    payload.extend_from_slice(SNAPSHOT_RESET);
    payload.extend_from_slice(bytes);
    payload
}

/// Rows a snapshot render shows: the content height, bounded by the viewport cap
/// the layout gave this block.
fn snapshot_visible_rows(content_rows: i64, viewport_cap: i64) -> i64 {
    content_rows.min(viewport_cap.max(1)).max(1)
}

/// Identity of one rendered snapshot: columns, the rows it shows, whether it
/// fits its cap (so it settles to its content instead of scrolling internally),
/// and the generation of the text being displayed.
///
/// Two renders with equal stamps produce identical bytes and geometry, so the
/// second is pure churn — and churn is not free here: a re-feed within the same
/// main-loop iteration is what duplicated block output. Keying this on the *cap*
/// instead of the rows it yields is what made every new block render twice — a
/// short block's height is its content either way, but the cap it was measured
/// against changes from the map-time default to the layout's fitted value.
/// `(effective_cols, visible_rows, fits, generation)` — see
/// [`stamp_change_needs_refeed`] for which half is content and which geometry.
/// Identity of what a card's output VTE currently holds: wrap columns, visible
/// rows, whether the whole document fits, and which displayed text generation
/// produced it. Two equal stamps mean the parsed ring and the window onto it
/// are both unchanged; any difference means a re-feed or a re-window happened,
/// which moves every native search position inside that VTE.
pub(crate) type RenderStamp = (i64, i64, bool, u64);

/// Keep render identity even when geometry/text stamps repeat. Explicit feeds
/// advance the revision; map/refit probes that leave the stamp alone do not.
pub(crate) struct RenderStampState {
    stamp: Cell<RenderStamp>,
    revision: Cell<u64>,
    pending_feed: Cell<Option<u64>>,
}

impl RenderStampState {
    fn new(stamp: RenderStamp) -> Self {
        Self {
            stamp: Cell::new(stamp),
            revision: Cell::new(0),
            pending_feed: Cell::new(None),
        }
    }

    fn get(&self) -> RenderStamp {
        self.stamp.get()
    }

    fn set(&self, stamp: RenderStamp) {
        // Never wrap back to a revision an outstanding callback could hold.
        self.revision.set(
            self.revision
                .get()
                .checked_add(1)
                .expect("finished-output render revision exhausted"),
        );
        self.stamp.set(stamp);
    }

    fn replace(&self, stamp: RenderStamp) -> RenderStamp {
        let previous = self.get();
        if previous != stamp {
            self.set(stamp);
        }
        previous
    }

    fn revision(&self) -> u64 {
        self.revision.get()
    }

    fn mark_feed_pending(&self) {
        self.pending_feed.set(Some(self.revision()));
    }

    fn pending_revision(&self) -> Option<u64> {
        self.pending_feed.get()
    }

    fn acknowledge_contents_changed(&self) {
        self.pending_feed.set(None);
    }
}

/// The stamp reported by a surface with no independently re-rendered snapshot.
/// Real card stamps always have positive columns and rows, so they cannot alias
/// this value.
pub(crate) const NEUTRAL_RENDER_STAMP: RenderStamp = (0, 0, false, 0);

fn output_render_stamp(
    cols: i64,
    content_rows: i64,
    viewport_cap: i64,
    generation: u64,
) -> RenderStamp {
    (
        cols,
        snapshot_visible_rows(content_rows, viewport_cap),
        content_rows <= viewport_cap,
        generation,
    )
}

/// Test-only view of [`output_render_stamp`], used by the find-state contract
/// without duplicating the stamp packing rule.
#[cfg(test)]
pub(crate) fn output_render_stamp_for_test(
    cols: i64,
    output_rows: i64,
    cap: i64,
    generation: u64,
) -> RenderStamp {
    output_render_stamp(cols, output_rows, cap, generation)
}

/// Render `bytes` into a read-only finished VTE. Keep a generous temporary
/// scrollback while feeding: the logical/visual row estimate can still be smaller
/// than VTE's real result for cursor movement, CR redraws, combining glyphs and
/// other terminal semantics. Short blocks expand to their exact buffer height;
/// long blocks keep that scrollback inside their configured viewport.
// Keep the existing geometry arguments explicit; render_state only tracks ownership.
#[allow(clippy::too_many_arguments)]
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
pub(crate) fn render_bytes_into_finished_vte(
    vte: &vte4::Terminal,
    text: &str,
    cols: i64,
    output_rows: i64,
    viewport_cap: i64,
    capture_rows: i64,
    expand_to_buffer: bool,
    render_state: &RenderStampState,
) {
    #[cfg(test)]
    super::alt_screen::trace_find_render("render-before-reset-feed", vte);

    let display_text = output_display_text(text);
    // Start from a small measuring grid. If we allocate the estimated full
    // height before feeding, VTE's adjustment cannot distinguish rows that
    // contain output from unused rows in that grid; the settling pass then
    // preserves those unused rows as a large blank tail. Overflow is retained
    // in scrollback and `settle_finished_terminal_after_feed` expands the widget
    // to the exact buffer span after VTE has processed the bytes.
    let requested_visible_rows = settle_probe_rows(output_rows.min(viewport_cap));
    let overflow_rows = output_rows
        .saturating_sub(requested_visible_rows)
        .saturating_add(64);
    let requested_scrollback = capture_rows.max(overflow_rows).max(64);
    let (cols, visible_rows, scrollback) =
        bounded_finished_vte_geometry(cols, requested_visible_rows, requested_scrollback);
    vte.set_scroll_on_output(false);
    // Size and arm scrollback BEFORE reset/feed. Reset may clamp the grid on some
    // VTE builds, so both are reasserted before processing the snapshot bytes.
    vte.set_size(cols.max(1), visible_rows);
    vte.set_scrollback_lines(scrollback);
    vte.reset(true, true);
    vte.set_size(cols.max(1), visible_rows);
    vte.set_scrollback_lines(scrollback);
    feed_snapshot_bytes(vte, display_text.as_bytes());
    render_state.mark_feed_pending();
    #[cfg(test)]
    super::alt_screen::trace_find_render("render-after-queued-feed", vte);
    if expand_to_buffer {
        settle_finished_terminal_after_feed(vte, visible_rows, viewport_cap.max(visible_rows));
    }
    if let Some(adj) = vte.vadjustment() {
        adj.set_value(adj.lower());
    }
    settle_vte_to_top(vte);
}

/// The small measuring grid a settle starts from.
///
/// `fit_finished_terminal_to_content` clamps what it measures up to the floor it
/// is given, so the floor has to be small enough that an over-counted snapshot
/// can still shrink to the rows VTE really drew. Both the feed path and the
/// re-window path go through here so the two cannot drift apart.
fn settle_probe_rows(rows: i64) -> i64 {
    rows.clamp(1, 32)
}

/// Whether a render-stamp change means the bytes in VTE are wrong, or only the
/// window onto them.
///
/// The stamp is `(effective_cols, visible_rows, fits, generation)`. Columns
/// decide how the transcript wraps and the generation identifies which text is
/// displayed; those two are the content. The other two are geometry, and
/// geometry alone never invalidates a parsed ring.
fn stamp_change_needs_refeed(previous: RenderStamp, next: RenderStamp) -> bool {
    previous.0 != next.0 || previous.3 != next.3
}

/// Re-window a finished VTE that already holds the right bytes.
///
/// How many rows a card SHOWS is not a property of what was fed into it: the
/// transcript is already parsed and sitting in VTE's ring, and the visible grid
/// is a window onto that ring. `render_bytes_into_finished_vte` was being used
/// for this anyway, which reset the terminal and re-parsed the whole snapshot —
/// up to a 1.3 MB re-parse per card. The re-fit sweep that asks for it is
/// driven from the frame clock, so dragging a window edge re-parsed every
/// mapped long block on every frame of the drag.
///
/// The scrollback dance mirrors `render_bytes_into_finished_vte`: arm a
/// generous limit first so no `set_size` in either direction can trim the ring,
/// then settle on the real one, which keeps screen + scrollback at exactly the
/// same total the feed path left behind.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
fn rewindow_finished_vte(
    vte: &vte4::Terminal,
    cols: i64,
    visible_rows: i64,
    requested_scrollback: i64,
    settle_cap: Option<i64>,
) {
    #[cfg(test)]
    super::alt_screen::trace_find_render("rewindow-before", vte);

    let (cols, visible_rows, scrollback) =
        bounded_finished_vte_geometry(cols, visible_rows.max(1), requested_scrollback.max(64));
    vte.set_scrollback_lines(bounded_finished_vte_max_rows(cols));
    vte.set_size(cols.max(1), visible_rows);
    vte.set_scrollback_lines(scrollback);
    if let Some(cap) = settle_cap {
        // Same probe floor the feed path hands the settle. `fit_finished_terminal_to_content`
        // clamps its measurement UP to this floor, so passing the full row estimate would
        // stop an over-counted snapshot from ever shrinking to what VTE actually rendered —
        // `strip_ansi` replays horizontal motion only, so CUU/EL progress output counts far
        // more rows than it draws.
        settle_finished_terminal_after_feed(
            vte,
            settle_probe_rows(visible_rows),
            cap.max(visible_rows),
        );
    }
    if let Some(adj) = vte.vadjustment() {
        adj.set_value(adj.lower());
    }
    settle_vte_to_top(vte);
    #[cfg(test)]
    super::alt_screen::trace_find_render("rewindow-after", vte);
}

/// Convert logical line breaks to terminal line breaks before feeding a VTE.
///
/// `Terminal::feed` follows terminal semantics: a bare LF moves down but keeps
/// the current column. Captured command text, however, uses ordinary Rust
/// newlines between pasted/continued input lines. Feeding those bytes directly
/// made every continuation start underneath the end of the preceding line.
fn terminalize_line_breaks(bytes: &[u8]) -> Vec<u8> {
    let extra_crs = bytes
        .iter()
        .enumerate()
        .filter(|&(i, &b)| b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'))
        .count();
    if extra_crs == 0 {
        return bytes.to_vec();
    }

    let mut terminal_bytes = Vec::with_capacity(bytes.len() + extra_crs);
    for (i, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' && (i == 0 || bytes[i - 1] != b'\r') {
            terminal_bytes.push(b'\r');
        }
        terminal_bytes.push(byte);
    }
    terminal_bytes
}

impl FinishedBlock {
    /// Returns the ANSI-stripped view of `full_output`, populating the cache on
    /// first call. Caller passes a closure to handle the cached string by ref to
    /// avoid an extra clone — `stripped_output` lives in a `RefCell` so we can't
    /// hand out a `Ref` that outlives the borrow.
    pub(crate) fn with_stripped_output<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        if self.stripped_output.borrow().is_none() {
            let s = strip_ansi(&self.full_output.borrow());
            *self.stripped_output.borrow_mut() = Some(s);
        }
        let guard = self.stripped_output.borrow();
        f(guard.as_deref().unwrap_or(""))
    }

    /// The transcript a search should scan: whatever this card is displaying.
    ///
    /// Counting a hit in a line the filter has hidden makes the VTE's own
    /// `search_find_next` come up empty, and the find pass reads that as "no
    /// matches" — then clears the query for the **whole session**, not just for
    /// this block. One filtered card could therefore zero the result count for
    /// every other card.
    ///
    /// `try_borrow`: the filter's apply closure holds this mutably while it
    /// re-renders, on the same main loop. Falling back to the full transcript
    /// there can over-count inside one block for one pass; it cannot invalidate
    /// the pass.
    pub(crate) fn with_searchable_output<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        match self.displayed_output.try_borrow() {
            Ok(displayed) => match displayed.as_deref() {
                Some(filtered) => f(filtered),
                None => f(&self.full_output.borrow()),
            },
            Err(_) => f(&self.full_output.borrow()),
        }
    }

    pub(super) fn from_retained(
        block: &BlockData,
        config: &Config,
        cols: i64,
        background: Option<RGBA>,
    ) -> Self {
        Self::new_with_pool(
            block.id,
            &block.prompt,
            &block.cmd,
            block.cmd_markup.as_deref(),
            &block.output,
            block.exit_code,
            config,
            block.duration_ms,
            block.end_time_ms,
            block.cwd.as_deref(),
            cols,
            &[],
            block.output.len(),
            None,
            FinishedBlockPrecomputed {
                finished_document: block
                    .finished_document
                    .as_ref()
                    .filter(|document| document.archive.text == block.output)
                    .cloned(),
                ..FinishedBlockPrecomputed::documents(config, background)
            },
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: u64,
        prompt: &str,
        cmd: &str,
        cmd_ansi: Option<&str>,
        output: &str,
        exit_code: Option<i32>,
        config: &Config,
        duration_ms: Option<u64>,
        end_time_ms: Option<u64>,
        cwd: Option<&str>,
        cols: i64,
    ) -> Self {
        Self::new_with_pool(
            id,
            prompt,
            cmd,
            cmd_ansi,
            output,
            exit_code,
            config,
            duration_ms,
            end_time_ms,
            cwd,
            cols,
            &[],
            output.len(),
            None,
            FinishedBlockPrecomputed::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_pool(
        id: u64,
        prompt: &str,
        cmd: &str,
        cmd_ansi: Option<&str>,
        output: &str,
        exit_code: Option<i32>,
        config: &Config,
        duration_ms: Option<u64>,
        end_time_ms: Option<u64>,
        cwd: Option<&str>,
        cols: i64,
        // Kitty-graphics textures decoded while this command ran, mounted under
        // the text output. Session history stays text-only, so restored blocks
        // pass an empty slice.
        images: &[gtk::gdk::Texture],
        plain_output_bytes: usize,
        recycled: Option<gtk::Box>,
        precomputed: FinishedBlockPrecomputed,
    ) -> Self {
        let is_background = cmd.trim().is_empty();
        let chat = config.terminal_mode == crate::config::TerminalMode::Chat;
        let reference_block = config.terminal_mode == crate::config::TerminalMode::Block;
        let cols = cols.clamp(1, MAX_FINISHED_VTE_COLUMNS);
        let estimated_retained_bytes = precomputed.retained_bytes.unwrap_or_else(|| {
            estimated_live_finished_block_retained_bytes(
                prompt,
                cmd,
                cmd_ansi,
                output,
                plain_output_bytes,
                cwd,
                cols,
                images,
            )
            .saturating_add(
                precomputed
                    .finished_document
                    .as_deref()
                    .map_or(0, FinishedDocument::retained_bytes),
            )
        });

        // Keep ordinary output on the outer continuous canvas, but cap very long
        // snapshots. GTK cannot allocate an arbitrarily tall single widget, so
        // long blocks retain VTE's private scrollback inside this viewport.
        let output_rows = precomputed
            .output_rows
            .unwrap_or_else(|| output_visual_row_count(output, cols));
        let estimated_visible_rows = bounded_finished_viewport_rows(
            cols,
            output_rows
                .min(config.finished_block_viewport_rows as i64)
                .max(1),
        );
        let (_, viewport_cap, _) = bounded_finished_vte_geometry(
            cols,
            (config.finished_block_viewport_rows as i64).max(1),
            0,
        );
        let dynamic_viewport_rows = Rc::new(Cell::new(viewport_cap));
        let (_, max_expanded_cap, _) = bounded_finished_vte_geometry(
            cols,
            (config.finished_block_max_expanded_rows as i64)
                .min(1000)
                .max(viewport_cap),
            0,
        );
        let long_output = output_rows > viewport_cap;
        // Mirrors create_finished_terminal's temporary capture budget. It is a
        // limit, not an eagerly allocated grid, and is removed after each feed.
        let capture_rows = (config.truncation_threshold_lines as i64).max(4096);

        let outer = if let Some(reused) = recycled {
            while let Some(child) = reused.first_child() {
                reused.remove(&child);
            }
            reused.remove_css_class("block-hovered");
            reused.remove_css_class("block-selected");
            reused.remove_css_class("block-selection-active");
            reused.remove_css_class("block-bookmarked");
            // A pooled widget keeps every class it was last given, so the new
            // block's status stripe would sit under the recycled one (and a
            // later rule such as `.block-interrupted` would win over it).
            for class in BlockStatus::STRIPE_CLASSES {
                reused.remove_css_class(class);
            }
            // Same for the lifecycle notice. Only a degraded record sets one,
            // and only as an `if let Some` with no `else`, so a healthy card
            // built on a recycled shell inherited the dead block's explanation
            // of why *its* status could not be trusted.
            reused.set_has_tooltip(false);
            reused
        } else {
            let b = gtk::Box::new(Orientation::Vertical, 0);
            b.add_css_class("block-finished");
            b
        };
        // Pooled cards must not inherit the placeholder geometry of whatever
        // block last used them; virtualization owns this request from here on.
        outer.set_hexpand(true);
        outer.set_vexpand(false);
        if !reference_block {
            outer.remove_css_class("block-reference-card");
        }
        // A recycled shell belongs to this pane's current presentation, never
        // the mutable global preference or its previous pooled record.
        if chat {
            outer.add_css_class("chat-turn");
            outer.remove_css_class("block-reference-card");
        } else {
            outer.remove_css_class("chat-turn");
        }
        outer.set_height_request(-1);
        // A pooled card may also have been hidden outright by an alt-screen
        // takeover; a new block always starts on screen.
        outer.set_visible(true);
        // One level below the card: virtualization hides this and pins the
        // card's height, so an off-screen block keeps its place in the document
        // instead of collapsing it. See `set_virtualized`.
        let content = gtk::Box::new(Orientation::Vertical, 0);
        content.set_hexpand(true);
        content.set_vexpand(false);
        outer.append(&content);
        apply_card_density(&outer, config.block_compact);

        // Status stripe: green on success, red on failure, cyan for output
        // emitted while the shell prompt was idle (Warp background blocks),
        // neutral when the shell never reported a status.
        let status = block_status(Some(cmd), exit_code);
        outer.add_css_class(status.stripe_class());

        // Add hover highlighting to show block is interactive (and reveal the
        // quick-action buttons). The action box is created below; it's wired into
        // these handlers after construction.
        let hover_ctrl = gtk::EventControllerMotion::new();

        // ── Header row ──────────────────────────────────────────────────────
        let header_row = gtk::Box::new(Orientation::Horizontal, 8);
        header_row.add_css_class("block-header");
        // The output surface keeps VTE's native text selection, so selection
        // lives on this header strip. Make the otherwise subtle interaction
        // discoverable without adding permanent visual chrome to every block.
        header_row.set_tooltip_text(Some(if is_background {
            "Click to select · Shift-click range · Ctrl+Shift-click toggle"
        } else {
            "Click to select · Shift-click range · Ctrl+Shift-click toggle · Enter recalls"
        }));
        apply_header_density(&header_row, config.block_compact);
        if chat {
            header_row.set_spacing(6);
        }

        // Warp-style accent prompt chevron. Leads the header rather than the
        // command row; see the command-row comment below.
        let chevron = gtk::Label::new(Some("\u{276f}"));
        chevron.add_css_class("block-prompt-chevron");
        chevron.set_visible(!is_background && !chat);
        header_row.append(&chevron);

        // Bookmark marker (gutter marker), hidden until the block is bookmarked.
        let bookmark_star = gtk::Image::from_icon_name("user-bookmarks-symbolic");
        bookmark_star.add_css_class("block-bookmark-star");
        bookmark_star.update_property(&[gtk::accessible::Property::Label("Bookmarked block")]);
        bookmark_star.set_halign(gtk::Align::Start);
        bookmark_star.set_visible(false);
        header_row.append(&bookmark_star);

        // Status icon: success, failure, asynchronous/background output, or an
        // unknown result when the shell reported nothing.
        let (status_icon_name, status_class, status_accessible_label) = status.icon();
        let status_icon = gtk::Image::from_icon_name(status_icon_name);
        status_icon.add_css_class(status_class);
        status_icon.set_tooltip_text(status.icon_tooltip());
        status_icon.update_property(&[gtk::accessible::Property::Label(status_accessible_label)]);
        status_icon.set_halign(gtk::Align::Start);
        header_row.append(&status_icon);

        if is_background {
            let background_chip = gtk::Label::new(Some("Background output"));
            background_chip.add_css_class("block-background-chip");
            background_chip.set_halign(gtk::Align::Start);
            header_row.append(&background_chip);
        }

        // Lifecycle chip: shown only when this record's completion is not fully
        // trusted. It used to be a card-level tooltip, which is the one place a
        // caveat about an exit code cannot be seen — the header's own chips and
        // buttons shadow it, and a tooltip has to be hunted for. The full
        // explanation is this chip's tooltip, where nothing can shadow it.
        let lifecycle_chip = gtk::Label::new(None);
        lifecycle_chip.add_css_class("block-lifecycle-chip");
        lifecycle_chip.set_halign(gtk::Align::Start);
        lifecycle_chip.set_max_width_chars(14);
        lifecycle_chip.set_ellipsize(gtk::pango::EllipsizeMode::End);
        lifecycle_chip.set_visible(false);
        header_row.append(&lifecycle_chip);

        // Chat reads as a compact message: surplus width belongs after the
        // metadata, never between its chips. Block retains wrapping context.
        let metadata: gtk::Widget = if chat {
            let row = gtk::Box::new(Orientation::Horizontal, 6);
            row.add_css_class("chat-context");
            row.upcast()
        } else {
            let row = gtk::FlowBox::new();
            row.set_selection_mode(gtk::SelectionMode::None);
            row.set_min_children_per_line(1);
            row.set_max_children_per_line(8);
            row.set_column_spacing(6);
            row.set_row_spacing(2);
            row.upcast()
        };
        metadata.add_css_class("block-context");
        metadata.set_halign(gtk::Align::Fill);
        metadata.set_hexpand(!chat);
        let append_metadata = |label: &gtk::Label| {
            if let Some(row) = metadata.downcast_ref::<gtk::Box>() {
                label.add_css_class("chat-meta-chip");
                label.set_hexpand(false);
                label.set_single_line_mode(true);
                label.set_xalign(0.0);
                if label.ellipsize() != gtk::pango::EllipsizeMode::None {
                    label.set_width_chars(1);
                }
                row.append(label);
            } else if let Some(row) = metadata.downcast_ref::<gtk::FlowBox>() {
                row.insert(label, -1);
            }
        };

        // Context chips (Warp-style): cwd pill + git-branch pill.
        if let Some(cwd_path) = cwd {
            let shortened = shorten_path(cwd_path);
            let cwd_chip = gtk::Label::new(Some(&format!("Folder: {shortened}")));
            cwd_chip.add_css_class("block-chip");
            // The chip shows `…/two/tail`; the tooltip is where the rest of a
            // deep path lives.
            cwd_chip.set_tooltip_text(Some(cwd_path));
            cwd_chip.set_halign(gtk::Align::Start);
            cwd_chip.set_ellipsize(gtk::pango::EllipsizeMode::Start);
            cwd_chip.set_max_width_chars(40);
            append_metadata(&cwd_chip);

            if let Some(branch) = git_branch_for(cwd_path) {
                let git_chip = gtk::Label::new(Some(&format!("Branch: {branch}")));
                git_chip.add_css_class("block-chip-git");
                git_chip.set_halign(gtk::Align::Start);
                git_chip.set_ellipsize(gtk::pango::EllipsizeMode::End);
                git_chip.set_max_width_chars(28);
                git_chip.set_tooltip_text(Some(&format!("Branch: {branch}")));
                append_metadata(&git_chip);
            }
        }

        if chat {
            header_row.append(&metadata);
        }

        // A selected card is a lightweight navigation mode. Put its actual
        // keyboard actions on screen instead of requiring the user to remember
        // them. This label deliberately precedes the expanding spacer: it
        // spends the spacer's slack before the status and primary actions.
        // Secondary metadata lives independently beneath this row.
        let selection_hint = gtk::Label::new(None);
        selection_hint.add_css_class("block-selection-hint");
        selection_hint.set_accessible_role(gtk::AccessibleRole::Status);
        selection_hint.set_visible(false);
        // Escape is first, so end ellipsis in a narrow split preserves the
        // universal way out before trimming lower-priority actions.
        selection_hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
        // Reserve the complete universal exit even when metadata/actions crowd
        // a narrow header, while still capping the longest capability row.
        selection_hint.set_width_chars(super::SELECTION_HINT_MIN_CHARS);
        selection_hint.set_max_width_chars(super::SELECTION_HINT_MAX_CHARS);
        header_row.append(&selection_hint);

        // Spacer
        let spacer = gtk::Box::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        header_row.append(&spacer);

        // Timestamp label
        if let Some(et_ms) = end_time_ms {
            let secs = et_ms / 1000;
            let local_offset = chrono_local_offset_secs();
            let local_secs = (secs as i64 + local_offset).rem_euclid(86400) as u64;
            let h = local_secs / 3600;
            let m = (local_secs % 3600) / 60;
            let sec = local_secs % 60;
            let ts_label = gtk::Label::new(Some(&format!("{:02}:{:02}:{:02}", h, m, sec)));
            ts_label.add_css_class("block-header-label");
            if let Some(completed) = i64::try_from(secs)
                .ok()
                .and_then(|secs| glib::DateTime::from_unix_local(secs).ok())
                .and_then(|time| time.format("%Y-%m-%d %H:%M:%S %Z").ok())
            {
                let detail = format!("Completed: {completed}");
                ts_label.set_tooltip_text(Some(&detail));
                ts_label.update_property(&[gtk::accessible::Property::Label(&detail)]);
            }
            append_metadata(&ts_label);
        }

        // Duration badge. Shares Unified's formatter: the card used to round
        // whole minutes off a float, so a 90-second command was labelled `2m`
        // and an hour was labelled `60m`.
        if let Some(dur_ms) = duration_ms {
            let duration_text = super::unified_chrome::format_block_duration(dur_ms);
            let dur_label = gtk::Label::new(Some(&duration_text));
            dur_label.add_css_class("block-meta-badge");
            // The badge rounds; the tooltip does not. Comparing two runs of the
            // same build is the reason anyone reads this number at all.
            dur_label.set_tooltip_text(Some(&format!("{dur_ms} ms")));
            append_metadata(&dur_label);
        }

        // Exit code badge
        if let Some(text) = status.exit_badge() {
            let badge = gtk::Label::new(Some(&text));
            badge.add_css_class(status.exit_badge_class());
            badge.set_tooltip_text(status.exit_badge_tooltip().as_deref());
            if chat {
                header_row.insert_child_after(&badge, Some(&metadata));
            } else {
                header_row.append(&badge);
            }
        }

        // Quick-action buttons (hidden until the block is hovered). Handlers are
        // wired by the caller, which has access to the clipboard + active block.
        let action_box = gtk::Box::new(Orientation::Horizontal, 2);
        // Faded, not hidden. Hiding it removed ~150px from a hexpand header, so
        // every timestamp/duration/exit badge slid left on hover and snapped
        // back on leave — once per card while dragging the pointer down a list.
        // `can_target(false)` is load-bearing: an invisible-but-present button
        // would otherwise swallow the header clicks that select the block.
        action_box.add_css_class("block-action-box");
        reveal_block_actions(&action_box, false);
        // Keep status and primary actions visually distinct.
        action_box.set_margin_start(6);
        if chat {
            action_box.set_margin_start(0);
        }
        // Three distinct glyphs. The two copy actions shared `edit-copy` and
        // were therefore separable only by hovering for a tooltip, which is the
        // one thing a quick-action row exists to avoid.
        let copy_cmd_btn = icon_button("edit-copy-symbolic", "Copy command");
        let copy_output_btn = icon_button("text-x-generic-symbolic", "Copy output");
        let rerun_btn = icon_button(
            "insert-text-symbolic",
            "Recall command · fill prompt without running",
        );
        // Commandless background blocks retain output actions, find/filter,
        // bookmarks and selection, but cannot copy or recall a command.
        copy_cmd_btn.set_visible(!is_background);
        rerun_btn.set_visible(!is_background);
        let filter_btn = icon_button("edit-find-symbolic", "Filter output");
        let jump_bottom_btn = icon_button("go-bottom-symbolic", "Jump to bottom of this block");
        jump_bottom_btn.set_visible(long_output);
        // Expand button: appears only when output_rows > viewport_cap; toggles
        // the output VTE between the capped height and a roomier expanded height
        // (`finished_block_max_expanded_rows`). Wired below once output_rows and
        // the output VTE exist.
        let expand_btn = icon_button("view-fullscreen-symbolic", "Expand block");
        for btn in [&copy_cmd_btn, &copy_output_btn, &rerun_btn] {
            btn.add_css_class("block-action-btn");
            btn.add_css_class("flat");
            // A click runs the action and leaves focus where it was — the live
            // terminal, while an agent runs. Taking focus stranded the next
            // keys on the button: Enter re-ran the copy instead of reaching the
            // agent. The buttons stay reachable with Tab.
            btn.set_focus_on_click(false);
            action_box.append(btn);
        }
        // Less frequent output tools live in a keyboard-accessible overflow,
        // leaving the three copy/reuse actions stable in narrow split panes.
        let more = icon_button("view-more-symbolic", "Block actions");
        more.set_focus_on_click(false);
        more.add_css_class("flat");
        more.add_css_class("block-action-btn");
        // The backend binds the same guarded action on the card and button.
        // An unbound card must not offer an inert menu control.
        more.set_sensitive(false);
        let details_btn = gtk::Button::with_label("Review block details");
        details_btn.set_tooltip_text(Some("Review block details"));
        action_box.append(&more);
        header_row.append(&action_box);
        let focus = gtk::EventControllerFocus::new();
        {
            let actions = action_box.downgrade();
            focus.connect_enter(move |_| {
                if let Some(actions) = actions.upgrade() {
                    actions.add_css_class("block-actions-focused");
                    reveal_block_actions(&actions, true);
                }
            });
        }
        {
            let actions = action_box.downgrade();
            let card = outer.downgrade();
            focus.connect_leave(move |_| {
                if let (Some(actions), Some(card)) = (actions.upgrade(), card.upgrade()) {
                    actions.remove_css_class("block-actions-focused");
                    sync_block_actions(&card, &actions);
                }
            });
        }
        outer.add_controller(focus);

        let outer_for_enter = outer.clone();
        let action_box_for_enter = action_box.clone();
        hover_ctrl.connect_enter(move |_, _, _| {
            outer_for_enter.add_css_class("block-hovered");
            reveal_block_actions(&action_box_for_enter, true);
        });
        let outer_for_leave = outer.clone();
        let action_box_for_leave = action_box.clone();
        hover_ctrl.connect_leave(move |_| {
            outer_for_leave.remove_css_class("block-hovered");
            // Only the active edge of a multi-selection owns persistent actions.
            sync_block_actions(&outer_for_leave, &action_box_for_leave);
        });
        outer.add_controller(hover_ctrl);

        // Collapse toggle button
        let collapse_btn = icon_button("go-down-symbolic", "Hide output");
        collapse_btn.add_css_class("block-collapse-btn");
        collapse_btn.add_css_class("flat");
        collapse_btn.set_focus_on_click(false);
        header_row.append(&collapse_btn);

        content.append(&header_row);
        let review_shelf = gtk::Box::new(Orientation::Horizontal, 4);
        review_shelf.add_css_class("block-review-shelf");
        let review_btn = gtk::Button::with_label("Review selected blocks");
        review_btn.set_tooltip_text(Some(
            "Review full commands in terminal order before inserting; does not run",
        ));
        review_btn.add_css_class("flat");
        review_btn.set_hexpand(true);
        review_shelf.append(&review_btn);
        let clear_review_btn = icon_button("window-close-symbolic", "Clear block selection");
        clear_review_btn.add_css_class("flat");
        review_shelf.append(&clear_review_btn);
        review_shelf.set_visible(false);
        if !chat && metadata.first_child().is_some() {
            let mut child = metadata.first_child();
            while let Some(item) = child {
                item.set_focusable(false);
                child = item.next_sibling();
            }
            content.append(&metadata);
        }

        // ── VTE-rendered command + output ─────────────────────────────────
        content.append(&review_shelf);
        // Command VTE: single-row read-only renderer for the executed command.
        let cmd_bytes = rendered_command_bytes(cmd, cmd_ansi);
        // Captured command strings use logical newlines. Convert them to CRLF
        // for VTE so every pasted/continued line begins at the command column.
        let cmd_bytes = Rc::new(terminalize_line_breaks(&cmd_bytes));
        // Allocate every logical command row up front; VTE's post-feed pass
        // adds any further rows caused by soft wrapping or control sequences.
        let cmd_rows = cmd_bytes.iter().filter(|&&b| b == b'\n').count() as i64 + 1;
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let command_cols = if chat {
            chat_command_columns(cmd, cols)
        } else {
            cols
        };
        // The command's map handler below owns its real wrapped row budget.
        // A constructor-level one-logical-row settling pass can otherwise run
        // after the wrapped feed and discard its prefix before the command's
        // own settling pass expands it again (notably with the 12px default).
        #[cfg(anvil_shared_terminal)]
        let command_document = if (precomputed.document_command || !cfg!(test)) && !is_background {
            let font = crate::font::terminal_font_description(&config.font_desc, config);
            let display = jterm_core::review_input::safe_multiline_display(
                cmd,
                jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
            );
            let archival_command = cmd_ansi.and_then(|markup| {
                let archive =
                    jterm_core::screen_replay::project_bounded_command_archive(markup, &display)?;
                jterm_gtk_view::FinishedTextView::archived_command(
                    &display,
                    &archive,
                    font.clone(),
                    config.default_font_scale,
                    config.foreground,
                    &config.palette,
                )
            });
            let command = archival_command
                .or_else(|| {
                    let highlighted = if display == cmd && cmd_ansi.is_none_or(str::is_empty) {
                        std::borrow::Cow::Borrowed(cmd_bytes.as_slice())
                    } else {
                        std::borrow::Cow::Owned(highlight_command_to_ansi(&display).into_bytes())
                    };
                    jterm_gtk_view::FinishedTextView::command(
                        &display,
                        &highlighted,
                        font.clone(),
                        config.default_font_scale,
                        config.foreground,
                        &config.palette,
                    )
                })
                .or_else(|| {
                    Some(jterm_gtk_view::FinishedTextView::plain_command(
                        &display,
                        font,
                        config.default_font_scale,
                        config.foreground,
                        &config.palette,
                    ))
                });
            command.inspect(|command| {
                command.set_terminal_background(config.background);
                command.set_background(precomputed.document_background.filter(|_| !chat));
                command.install_links(crate::shared_terminal::SharedTerminal::document_links());
            })
        } else {
            None
        };
        #[cfg(all(anvil_shared_terminal, any(anvil_vte_oracle, anvil_legacy_renderer)))]
        let uses_command_vte = !is_background && command_document.is_none();
        #[cfg(not(anvil_shared_terminal))]
        let uses_command_vte = !is_background;
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let command_vte = uses_command_vte.then(|| {
            let terminal = create_finished_terminal(
                config,
                command_cols,
                cmd_rows.max(1),
                cmd_rows.max(1),
                false,
            );
            if chat {
                terminal.set_hexpand(false);
                terminal.add_css_class("chat-command-terminal");
                terminal.set_color_background(&RGBA::new(0.0, 0.0, 0.0, 0.0));
            }
            terminal
        });
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let command_render_cols = Rc::new(Cell::new(0_i64));
        // Defer feeds until the widget is actually mapped — VTE's internal
        // grid resize from set_size() doesn't take effect until the widget is
        // realized, so feeding immediately wraps content at a smaller default
        // width (the ls-output misalignment bug). connect_map fires once the
        // widget has been allocated, when the grid actually matches set_size.
        // One-shot: re-mapping during scroll must not re-feed.
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(command_vte) = &command_vte {
            let cmd_bytes_for_map = cmd_bytes.clone();
            let cols_for_map = command_cols.max(1);
            let cmd_rows_for_map = cmd_rows.max(1);
            let command_render_cols = command_render_cols.clone();
            command_vte.connect_map(move |w| {
                let effective_cols = effective_render_cols(w, cols_for_map);
                if command_render_cols.replace(effective_cols) == effective_cols {
                    return;
                }
                let rendered_rows = output_visual_row_count(
                    &String::from_utf8_lossy(cmd_bytes_for_map.as_slice()),
                    effective_cols,
                )
                .max(cmd_rows_for_map);
                let (effective_cols, rendered_rows, scrollback) =
                    bounded_finished_vte_geometry(effective_cols, rendered_rows, 0);
                w.set_size(effective_cols, rendered_rows);
                w.set_scrollback_lines(scrollback);
                w.reset(true, true);
                w.set_size(effective_cols, rendered_rows);
                w.set_scrollback_lines(scrollback);
                feed_snapshot_bytes(w, cmd_bytes_for_map.as_slice());
                settle_finished_terminal_after_feed(w, rendered_rows, rendered_rows);
                // Gtk may otherwise allocate this VTE at one row, leaving the
                // continuation lines in its internal scrollback.
                let ch = w.char_height() as i32;
                if ch > 0 {
                    w.set_height_request(finished_vte_height_px(rendered_rows, ch));
                }
            });
        }

        // Output VTE: full output fed once on first map and allocated at its
        // complete wrapped height. The outer ScrolledWindow is the sole
        // vertical canvas; `displayed_output` keeps filter re-renders in sync.
        let full_output: Rc<RefCell<String>> = Rc::new(RefCell::new(output.to_string()));
        let displayed_output: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let output_scrollable = output_rows > viewport_cap;
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let initial_visible_rows = output_rows.min(viewport_cap).clamp(1, 32);
        #[cfg(anvil_shared_terminal)]
        let (output_archive, output_projection_clipped, output_projection_notice) = if !cfg!(test)
            || (precomputed.document_output && (precomputed.document_command || is_background))
        {
            match precomputed.finished_document.clone() {
                Some(document) => {
                    let notice = document.projection_notice();
                    (Some(document), false, notice)
                }
                None => {
                    let projection = precomputed.clipped_output.unwrap_or_else(|| {
                        FinishedDocument::project_for_display(
                            output,
                            (finished_output_display_size(cols).0, 0),
                        )
                    });
                    let notice = projection.notice();
                    (
                        Some(Arc::new(projection.document)),
                        projection.clipped,
                        notice,
                    )
                }
            }
        } else {
            (None, false, None)
        };
        #[cfg(anvil_shared_terminal)]
        let stripped_output = output_archive
            .as_ref()
            .filter(|_| !output_projection_clipped)
            .map(|document| document.archive.text.clone());
        #[cfg(not(anvil_shared_terminal))]
        let stripped_output = None;
        #[cfg(anvil_shared_terminal)]
        let output_document = output_archive.as_deref().map(|document| {
            let output = jterm_gtk_view::FinishedTextView::output(
                &document.archive,
                crate::font::terminal_font_description(&config.font_desc, config),
                config.default_font_scale,
                config.foreground,
                &config.palette,
            );
            if is_background {
                output
                    .widget()
                    .update_property(&[gtk::accessible::Property::Label("Background output")]);
            }
            output.set_terminal_background(config.background);
            output.set_background(precomputed.document_background.filter(|_| !chat));
            output.install_links(crate::shared_terminal::SharedTerminal::document_links());
            let view =
                jterm_gtk_view::FinishedOutputView::new(output, viewport_cap, max_expanded_cap);
            view.set_projection_notice(output_projection_notice);
            view
        });
        #[cfg(all(anvil_shared_terminal, any(anvil_vte_oracle, anvil_legacy_renderer)))]
        let uses_output_vte = output_document.is_none();
        #[cfg(all(
            anvil_shared_terminal,
            not(any(anvil_vte_oracle, anvil_legacy_renderer))
        ))]
        let uses_output_vte = false;
        #[cfg(not(anvil_shared_terminal))]
        let uses_output_vte = true;
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let output_vte = uses_output_vte.then(|| {
            let output_vte = create_finished_terminal(
                config,
                cols,
                initial_visible_rows,
                initial_visible_rows,
                !output_scrollable,
            );
            output_vte.set_height_request(finished_vte_height_px(
                initial_visible_rows,
                estimated_cell_height_px(config),
            ));
            output_vte
        });
        // Tracks whether the user has toggled this block to its expanded
        // height. Survives unmap/remap so re-feeding picks the right cap.
        let expanded: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let render_stamp = Rc::new(RenderStampState::new(NEUTRAL_RENDER_STAMP));
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            let render_stamp = Rc::downgrade(&render_stamp);
            output_vte.connect_contents_changed(move |_| {
                if let Some(render_stamp) = render_stamp.upgrade() {
                    // Finished outputs have no PTY. Supported VTE versions drain
                    // queued app-fed bytes before emitting this signal.
                    render_stamp.acknowledge_contents_changed();
                }
            });
        }
        let displayed_generation: Rc<Cell<u64>> = Rc::new(Cell::new(0));
        // Construction already paid for the initial transcript scan. Seed the
        // cache so a first map at the recorded width, and every same-width
        // virtualization remap after it, can reuse those rows.
        let visual_rows_cache = Rc::new(Cell::new(Some(OutputVisualRowsCacheEntry {
            effective_cols: cols,
            displayed_generation: 0,
            rows: output_rows,
        })));
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            let cols_for_map = cols.max(1);
            let cap_for_map = dynamic_viewport_rows.clone();
            let fallback_cap_for_map = viewport_cap;
            let max_for_map = max_expanded_cap;
            let full_for_map = full_output.clone();
            let displayed_for_map = displayed_output.clone();
            let expanded_for_map = expanded.clone();
            let render_stamp_for_map = render_stamp.clone();
            let displayed_generation_for_map = displayed_generation.clone();
            let visual_rows_cache_for_map = visual_rows_cache.clone();
            let expand_btn_for_map = expand_btn.downgrade();
            let jump_btn_for_map = jump_bottom_btn.downgrade();
            output_vte.connect_map(move |w| {
                let full = full_for_map.borrow();
                let displayed = displayed_for_map.borrow();
                let text = displayed.as_deref().unwrap_or(full.as_str());
                let effective_cols = effective_render_cols(w, cols_for_map);
                let rows = cached_output_visual_row_count(
                    &visual_rows_cache_for_map,
                    text,
                    effective_cols,
                    displayed_generation_for_map.get(),
                );
                // Fit against the pane this card just entered. The global
                // layout pass now runs only on a real geometry change, so a
                // freshly appended (or re-virtualized) card has to establish
                // its own cap here rather than waiting to be swept up.
                let fitted_cap = bounded_finished_viewport_rows(
                    effective_cols,
                    fitted_output_rows_for_widget(w, fallback_cap_for_map, rows),
                );
                cap_for_map.set(fitted_cap);
                let requested_cap = if expanded_for_map.get() {
                    max_for_map
                } else {
                    fitted_cap
                };
                let cap = bounded_finished_viewport_rows(effective_cols, requested_cap);
                if let Some(expand_btn) = expand_btn_for_map.upgrade() {
                    expand_btn.set_visible(uses_output_vte && (rows > fitted_cap));
                }
                if let Some(jump_btn) = jump_btn_for_map.upgrade() {
                    jump_btn.set_visible(rows > fitted_cap);
                }
                let stamp = output_render_stamp(
                    effective_cols,
                    rows,
                    cap,
                    displayed_generation_for_map.get(),
                );
                let previous_stamp = render_stamp_for_map.replace(stamp);
                #[cfg(test)]
                super::alt_screen::trace_find_render(
                    &format!("output-map stamp={previous_stamp:?} -> {stamp:?}"),
                    w,
                );
                if previous_stamp == stamp {
                    return;
                }
                let visible_rows = snapshot_visible_rows(rows, cap);
                render_bytes_into_finished_vte(
                    w,
                    text,
                    effective_cols,
                    rows,
                    cap,
                    capture_rows,
                    rows <= cap,
                    &render_stamp_for_map,
                );
                // Pin a minimum pixel height so GTK's vertical Box layout cannot
                // shrink this VTE below what set_size requested. Without this,
                // finished VTEs can be allocated at ~1 row and VTE scrolls their
                // content into internal scrollback. Do not clear on unmap: GTK
                // virtual scrolling and ordinary layout churn can unmap visible
                // blocks transiently, and clearing there loses output if a later
                // remap is skipped or coalesced.
                let ch = w.char_height() as i32;
                if ch > 0 {
                    w.set_height_request(finished_vte_height_px(visible_rows, ch));
                }
                if rows <= cap {
                    pin_vte_to_top(w);
                    let w = w.clone();
                    glib::idle_add_local_once(move || pin_vte_to_top(&w));
                }
            });
        }

        // Show the expand toggle only when there's content beyond the cap.
        // Click swaps the output VTE between capped and expanded heights and
        // updates the icon (expand ↔ compress). The map handler reads the
        // shared `expanded` flag so a re-feed after scroll-off/on respects it.
        expand_btn.set_visible(output_rows > viewport_cap);
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            let expand_for_btn = expanded.clone();
            let viewport_for_btn = dynamic_viewport_rows.clone();
            let output_vte_for_btn = output_vte.clone();
            let full_for_btn = full_output.clone();
            let displayed_for_btn = displayed_output.clone();
            let cols_for_btn = cols.max(1);
            let render_stamp_for_btn = render_stamp.clone();
            let displayed_generation_for_btn = displayed_generation.clone();
            let visual_rows_cache_for_btn = visual_rows_cache.clone();
            expand_btn.connect_clicked(move |btn| {
                let now_expanded = !expand_for_btn.get();
                expand_for_btn.set(now_expanded);
                let full = full_for_btn.borrow();
                let displayed = displayed_for_btn.borrow();
                let text = displayed.as_deref().unwrap_or(full.as_str());
                let effective_cols = effective_render_cols(&output_vte_for_btn, cols_for_btn);
                let requested_cap = if now_expanded {
                    max_expanded_cap
                } else {
                    viewport_for_btn.get()
                };
                let cap = bounded_finished_viewport_rows(effective_cols, requested_cap);
                let rows = cached_output_visual_row_count(
                    &visual_rows_cache_for_btn,
                    text,
                    effective_cols,
                    displayed_generation_for_btn.get(),
                );
                let visible_rows = snapshot_visible_rows(rows, cap);
                render_stamp_for_btn.set(output_render_stamp(
                    effective_cols,
                    rows,
                    cap,
                    displayed_generation_for_btn.get(),
                ));
                render_bytes_into_finished_vte(
                    &output_vte_for_btn,
                    text,
                    effective_cols,
                    rows,
                    cap,
                    capture_rows,
                    rows <= cap,
                    &render_stamp_for_btn,
                );
                let ch = output_vte_for_btn.char_height() as i32;
                if ch > 0 {
                    output_vte_for_btn.set_height_request(finished_vte_height_px(visible_rows, ch));
                }
                if now_expanded {
                    set_output_action_label(btn, "Collapse to default height");
                } else {
                    set_output_action_label(btn, "Expand block");
                }
            });
        }

        // Command row: just the command VTE. The prompt chevron moved up into
        // the header, because as a sibling here it indented the command by its
        // own width while the output below started at the card's edge — two
        // left margins inside one card, for text meant to be read together.
        // Giving the *output* the matching indent instead was the other way to
        // align them, and it is not available: column count comes from the
        // terminal's pixel width, so the card would re-wrap `ls` differently
        // from the live pane the user watched it in.
        let cmd_row = super::command_row::CommandRow::new();
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(terminal) = &command_vte {
            cmd_row.append(terminal);
            if chat {
                super::command_row::fit(&cmd_row, terminal, command_cols, cmd);
                cmd_row.add_css_class("chat-command-capsule");
                cmd_row.set_hexpand(false);
            }
        }

        #[cfg(anvil_shared_terminal)]
        if let Some(command) = &command_document {
            cmd_row.append(command.widget());
            if chat {
                cmd_row.add_css_class("chat-command-capsule");
                super::command_row::fit_document(&cmd_row, command);
            }
        }

        content.append(&cmd_row);
        if chat {
            // Command first, followed by the left-aligned result's metadata.
            content.reorder_child_after(&cmd_row, None::<&gtk::Widget>);
        }
        cmd_row.set_visible(!is_background);
        // The per-block scrollbar rides an overlay, never a box sibling.
        //
        // As a sibling its ~14px came out of the terminal's own allocation, and
        // the condition that shows it — VTE's ring overflowing the visible page
        // — is itself a function of that width. So hiding it widened the
        // terminal by a column, the wider terminal rewrapped its ring to fewer
        // rows, the ring stopped overflowing, and the next frame hid it again:
        // a two-state layout loop that flickered the whole card (and the output
        // row inside it) at frame rate, for as long as the pane stayed open.
        // The loop closes entirely inside GTK — no anvil re-feed is involved —
        // so it cannot be broken by any of the render-stamp guards above it.
        // Overlaying the scrollbar breaks the width edge of that cycle; the
        // live card's scrollbar already rides its clip for the same reason.
        let output_box = gtk::Overlay::new();
        output_box.set_hexpand(true);
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(output_vte) = &output_vte {
            if reference_block {
                let body =
                    gtk::Box::new(Orientation::Horizontal, super::block_reference::OUTPUT_GAP);
                body.add_css_class("block-reference-output");
                body.set_margin_start(16);
                body.set_margin_end(16);
                let gutter = super::block_reference::output_gutter(
                    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                    output_vte,
                    full_output.clone(),
                    displayed_output.clone(),
                    displayed_generation.clone(),
                );
                body.append(&gutter);
                body.append(output_vte);
                output_box.set_child(Some(&body));
                // Observe native allocation without a tick or layout owner. A
                // width-only pane resize must redraw labels even at the same font.
                let observer = gtk::DrawingArea::new();
                observer.set_can_target(false);
                observer.set_focusable(false);
                let gutter = gutter.downgrade();
                observer.connect_resize(move |_, _, _| {
                    if let Some(gutter) = gutter.upgrade() {
                        gutter.queue_draw();
                    }
                });
                output_box.add_overlay(&observer);
                output_box.set_measure_overlay(&observer, false);
                output_box.set_clip_overlay(&observer, true);
            } else {
                output_box.set_child(Some(output_vte));
            }
            if chat {
                output_vte.add_css_class("chat-output-terminal");
                output_vte.set_color_background(&RGBA::new(0.0, 0.0, 0.0, 0.0));
            }
        }
        #[cfg(anvil_shared_terminal)]
        if let Some(output) = &output_document {
            if reference_block {
                let body =
                    gtk::Box::new(Orientation::Horizontal, super::block_reference::OUTPUT_GAP);
                body.add_css_class("block-reference-output");
                body.set_margin_start(16);
                body.set_margin_end(16);
                body.append(&output.text().output_gutter());
                body.append(output.widget());
                output_box.set_child(Some(&body));
            } else {
                output_box.set_child(Some(output.widget()));
            }
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let output_adjustment = output_vte
            .as_ref()
            .and_then(|terminal| terminal.vadjustment());
        #[cfg(all(
            anvil_shared_terminal,
            not(any(anvil_vte_oracle, anvil_legacy_renderer))
        ))]
        let output_adjustment = output_document.as_ref().map(|output| output.adjustment());
        let output_scrollbar =
            gtk::Scrollbar::new(Orientation::Vertical, output_adjustment.as_ref());
        output_scrollbar.add_css_class("block-output-scrollbar");
        output_scrollbar.set_visible(uses_output_vte && output_scrollable);
        output_scrollbar.set_tooltip_text(Some("Scroll within this block"));
        output_scrollbar.set_halign(gtk::Align::End);
        output_scrollbar.set_valign(gtk::Align::Fill);
        if let Some(adjustment) = output_adjustment {
            let scrollbar = output_scrollbar.downgrade();
            let sync_visibility = move |adjustment: &gtk::Adjustment| {
                if let Some(scrollbar) = scrollbar.upgrade() {
                    scrollbar.set_visible(
                        adjustment.upper() - adjustment.lower()
                            > adjustment.page_size() + f64::EPSILON,
                    );
                }
            };
            sync_visibility(&adjustment);
            adjustment.connect_changed(sync_visibility);
        }
        #[cfg(anvil_shared_terminal)]
        if let Some(output) = &output_document {
            output.bind_controls(&output_scrollbar, &expand_btn, &jump_bottom_btn);
        }
        output_box.add_overlay(&output_scrollbar);
        output_box.set_measure_overlay(&output_scrollbar, false);
        output_box.set_clip_overlay(&output_scrollbar, true);
        let output_widget: gtk::Widget = output_box.clone().upcast::<gtk::Widget>();
        // Sits directly above the text it qualifies. Hidden unless the capture
        // lost its head; `set_output_head_dropped` decides.
        let output_notice = gtk::Label::new(Some(OUTPUT_HEAD_DROPPED_NOTICE));
        output_notice.add_css_class("block-output-notice");
        output_notice.set_halign(gtk::Align::Start);
        output_notice.set_margin_start(18);
        output_notice.set_margin_end(8);
        output_notice.set_tooltip_text(Some(output_head_dropped_tooltip()));
        output_notice.set_visible(false);
        content.append(&output_notice);
        let output_head_dropped = Rc::new(Cell::new(false));
        content.append(&output_box);

        // Kitty graphics: append each decoded texture as a Picture under the
        // text output. Pictures preserve aspect ratio inside a max-height bound
        // so a tall plot doesn't push the next block off-screen; one shared box
        // lets the collapse chevron hide them together with the text output.
        let images_box: Option<gtk::Box> = if images.is_empty() {
            None
        } else {
            let ib = gtk::Box::new(Orientation::Vertical, 4);
            ib.add_css_class("block-images");
            ib.set_margin_start(18);
            ib.set_margin_end(8);
            ib.set_margin_bottom(4);
            for tex in images {
                let pic = gtk::Picture::for_paintable(tex);
                pic.set_can_shrink(true);
                pic.set_content_fit(gtk::ContentFit::Contain);
                pic.set_halign(gtk::Align::Start);
                // Cap displayed height so plots/screenshots stay within ~25
                // rows of block real estate; the outer history scrolls past.
                pic.set_size_request(-1, tex.height().clamp(64, 600));
                ib.append(&pic);
            }
            content.append(&ib);
            Some(ib)
        };

        let original_preview = Rc::new(
            precomputed
                .output_preview
                .unwrap_or_else(|| super::fold_preview::from_output(output)),
        );
        let collapsed_summary = gtk::Button::with_label(&collapsed_output_summary(
            output_rows,
            !output.trim().is_empty(),
            images.len(),
        ));
        collapsed_summary.set_focus_on_click(false);
        collapsed_summary.add_css_class("block-output-summary");
        collapsed_summary.add_css_class("flat");
        collapsed_summary.set_halign(gtk::Align::Start);
        collapsed_summary.set_margin_start(18);
        collapsed_summary.set_margin_end(8);
        collapsed_summary.set_margin_bottom(4);
        collapsed_summary.set_tooltip_text(Some("Show block output"));
        let summary_title = collapsed_summary.label().unwrap_or_default();
        set_folded_summary(&collapsed_summary, &summary_title, Some(&original_preview));
        collapsed_summary.set_visible(false);
        content.append(&collapsed_summary);

        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        if let Some(terminal) = &output_vte {
            crate::terminal::legacy_view::setup_terminal_click_handler(terminal);
        }

        #[cfg(anvil_shared_terminal)]
        let has_output = output_archive.as_ref().map_or_else(
            || !output.trim().is_empty(),
            |document| !document.archive.text.trim().is_empty(),
        );
        #[cfg(not(anvil_shared_terminal))]
        let has_output = !output.trim().is_empty();
        let has_images = images_box.is_some();
        copy_output_btn.set_sensitive(has_output);
        filter_btn.set_sensitive(has_output);
        if !has_output {
            copy_output_btn.set_tooltip_text(Some("No text output to copy"));
            filter_btn.set_tooltip_text(Some("No text output to filter"));
        }
        #[cfg(anvil_shared_terminal)]
        let has_projection_notice = output_projection_notice.is_some();
        #[cfg(not(anvil_shared_terminal))]
        let has_projection_notice = false;
        if !has_output && !has_projection_notice {
            output_widget.set_visible(false);
        }
        // Image-only commands (`kitten icat` with no text output) still keep a
        // working chevron so their Pictures can be folded away.
        if !has_output && !has_images {
            collapse_btn.set_sensitive(false);
            set_icon_button(&collapse_btn, "go-next-symbolic", "No output");
        } else if has_output {
            set_icon_button(
                &collapse_btn,
                "go-down-symbolic",
                &format!("Toggle output ({})", line_count_text(output_rows)),
            );
        }
        collapse_btn.update_state(&[gtk::accessible::State::Expanded(
            (has_output || has_images).then_some(true),
        )]);
        let collapsed_state: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let set_collapsed: Rc<dyn Fn(bool)> = {
            let collapsed_state = collapsed_state.clone();
            let output_widget = output_widget.downgrade();
            let output_notice = output_notice.downgrade();
            let output_head_dropped = output_head_dropped.clone();
            let collapsed_summary = collapsed_summary.downgrade();
            let collapse_btn = collapse_btn.downgrade();
            let images_box = images_box.as_ref().map(|ib| ib.downgrade());
            Rc::new(move |collapsed| {
                let (Some(output_widget), Some(collapsed_summary), Some(collapse_btn)) = (
                    output_widget.upgrade(),
                    collapsed_summary.upgrade(),
                    collapse_btn.upgrade(),
                ) else {
                    return;
                };
                if collapsed_state.replace(collapsed) == collapsed {
                    return;
                }
                collapse_btn.update_state(&[gtk::accessible::State::Expanded(Some(!collapsed))]);
                // Image-only blocks keep their empty output VTE hidden even
                // while expanded; only the Pictures fold and unfold.
                output_widget.set_visible(!collapsed && has_output);
                if let Some(notice) = output_notice.upgrade() {
                    notice.set_visible(!collapsed && has_output && output_head_dropped.get());
                }
                if let Some(ib) = images_box.as_ref().and_then(|ib| ib.upgrade()) {
                    ib.set_visible(!collapsed);
                }
                collapsed_summary.set_visible(collapsed);
                set_icon_button(
                    &collapse_btn,
                    if collapsed {
                        "go-next-symbolic"
                    } else {
                        "go-down-symbolic"
                    },
                    if collapsed {
                        "Show output"
                    } else {
                        "Hide output"
                    },
                );
            })
        };
        {
            let set_collapsed = set_collapsed.clone();
            // The summary's visibility is the one folded-state signal that also
            // works for image-only blocks, whose output VTE stays hidden even
            // while expanded.
            let collapsed_summary = collapsed_summary.downgrade();
            collapse_btn.connect_clicked(move |_| {
                if let Some(collapsed_summary) = collapsed_summary.upgrade() {
                    set_collapsed(!collapsed_summary.is_visible());
                }
            });
        }
        {
            let set_collapsed = set_collapsed.clone();
            collapsed_summary.connect_clicked(move |_| set_collapsed(false));
        }
        // Same shape as `toggle_filter`: a weak-only closure the menu and the
        // keyboard action can call without either of them knowing how folding
        // is implemented. A 400-line `cargo build` should not need a mouse.
        let toggle_collapsed: Rc<dyn Fn()> = {
            let set_collapsed = set_collapsed.clone();
            let collapsed_state = collapsed_state.clone();
            let can_fold = has_output || has_images;
            Rc::new(move || {
                if can_fold {
                    set_collapsed(!collapsed_state.get());
                }
            })
        };
        if !has_output && !has_images {
            set_icon_button(&collapse_btn, "go-next-symbolic", "No output");
            collapsed_summary.set_visible(false);
        }

        // Per-block output filter (Warp's BlockFilterQuery). Closing the
        // editor disables filtering but deliberately preserves the query/options;
        // reopening it reapplies the same filter, matching Warp's toggle behavior.
        let filter_enabled = Rc::new(Cell::new(false));
        let image_count = images.len();
        let filter_prompt = Rc::new(glib::WeakRef::<gtk::Widget>::new());
        let toggle_filter: Rc<dyn Fn()> = {
            // The filter editor is built on the FIRST toggle, not at card
            // construction. A search entry, three toggles, a spin button and a
            // status label are ~15-20 GtkWidgets per card — a third of the
            // whole history's widget population at the default block cap —
            // and they existed solely so a keystroke could make them visible.
            // Everything the builder needs is captured weakly (widgets) or by
            // Rc (state), exactly as the eager version captured it, so the
            // toggle closure the filter button owns still cannot keep the card
            // alive after eviction.
            type FilterRowHandles = (
                glib::WeakRef<gtk::Box>,
                glib::WeakRef<gtk::SearchEntry>,
                Rc<dyn Fn()>,
            );
            type FilterRowBuilder = dyn Fn(&gtk::Box, &gtk::Widget) -> Option<FilterRowHandles>;
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            let output_vte = output_vte.as_ref().map(ObjectExt::downgrade);
            #[cfg(anvil_shared_terminal)]
            let output_document = output_document.clone();
            #[cfg(anvil_shared_terminal)]
            let output_archive = output_archive.clone();
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            let expand_btn = expand_btn.downgrade();
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            let output_scrollbar = output_scrollbar.downgrade();
            let collapsed_summary = collapsed_summary.downgrade();
            let original_preview = original_preview.clone();
            let build_filter_row: Rc<FilterRowBuilder> = {
                let prompt = filter_prompt.clone();
                let button = filter_btn.downgrade();
                let full_output = full_output.clone();
                let displayed_output = displayed_output.clone();
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                let expanded = expanded.clone();
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                let dynamic_viewport_rows = dynamic_viewport_rows.clone();
                let filter_enabled = filter_enabled.clone();
                let render_stamp = render_stamp.clone();
                let displayed_generation = displayed_generation.clone();
                let visual_rows_cache = visual_rows_cache.clone();
                Rc::new(move |content: &gtk::Box, cmd_row: &gtk::Widget| {
                    let filter_row = gtk::Box::new(Orientation::Horizontal, 4);
                    filter_row.add_css_class("block-filter-row");
                    filter_row.set_visible(false);
                    filter_row.set_margin_start(12);
                    filter_row.set_margin_end(8);
                    filter_row.set_margin_top(2);
                    filter_row.set_margin_bottom(2);

                    let filter_entry = gtk::SearchEntry::new();
                    filter_entry.set_placeholder_text(Some("Filter output…"));
                    filter_entry.set_hexpand(true);
                    let regex_tg = gtk::ToggleButton::with_label(".*");
                    regex_tg.set_tooltip_text(Some("Regular expression"));
                    let case_tg = gtk::ToggleButton::with_label("Aa");
                    case_tg.set_tooltip_text(Some("Case sensitive"));
                    let invert_tg = gtk::ToggleButton::with_label("!");
                    invert_tg.set_tooltip_text(Some("Invert match (hide matching lines)"));
                    let ctx_spin = gtk::SpinButton::with_range(0.0, 9.0, 1.0);
                    ctx_spin.set_tooltip_text(Some("Lines of context around each match"));
                    ctx_spin.set_value(0.0);
                    let filter_status = gtk::Label::new(None);
                    filter_status.add_css_class("block-filter-status");
                    filter_status.set_halign(gtk::Align::Start);
                    for w in [&regex_tg, &case_tg, &invert_tg] {
                        w.add_css_class("flat");
                        w.add_css_class("block-filter-toggle");
                    }
                    // The live shortcut is unreachable while this row owns
                    // focus. Use the same button action to retain the query
                    // and clear its temporary output projection.
                    let keys = gtk::EventControllerKey::new();
                    let prompt = prompt.clone();
                    let button = button.clone();
                    keys.connect_key_pressed(move |_, key, code, modifiers| {
                        if !filter_row_key_closes(key, modifiers) || super::ime_gate::blocked() {
                            return glib::Propagation::Proceed;
                        }
                        let Some(button) = button.upgrade() else {
                            return glib::Propagation::Proceed;
                        };
                        crate::enter_ownership::claim_shortcut(code);
                        button.emit_clicked();
                        if let Some(prompt) = prompt.upgrade() {
                            prompt.grab_focus();
                        }
                        glib::Propagation::Stop
                    });
                    filter_entry.add_controller(keys);
                    filter_row.append(&filter_entry);
                    filter_row.append(&regex_tg);
                    filter_row.append(&case_tg);
                    filter_row.append(&invert_tg);
                    filter_row.append(&ctx_spin);
                    filter_row.append(&filter_status);

                    content.append(&filter_row);
                    content.reorder_child_after(&filter_row, Some(cmd_row));

                    let apply = {
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        let output_vte = output_vte.clone();
                        #[cfg(anvil_shared_terminal)]
                        let output_document = output_document.clone();
                        #[cfg(anvil_shared_terminal)]
                        let output_archive = output_archive.clone();
                        let full_output = full_output.clone();
                        let displayed_output = displayed_output.clone();
                        let filter_entry = filter_entry.downgrade();
                        let regex_tg = regex_tg.downgrade();
                        let case_tg = case_tg.downgrade();
                        let invert_tg = invert_tg.downgrade();
                        let ctx_spin = ctx_spin.downgrade();
                        let filter_status = filter_status.downgrade();
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        let expand_btn = expand_btn.clone();
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        let output_scrollbar = output_scrollbar.clone();
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        let expanded = expanded.clone();
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        let dynamic_viewport_rows = dynamic_viewport_rows.clone();
                        let collapsed_summary = collapsed_summary.clone();
                        let original_preview = original_preview.clone();
                        let filter_enabled = filter_enabled.clone();
                        let render_stamp = render_stamp.clone();
                        let displayed_generation = displayed_generation.clone();
                        let visual_rows_cache = visual_rows_cache.clone();
                        move || {
                            let (
                                Some(filter_entry),
                                Some(regex_tg),
                                Some(case_tg),
                                Some(invert_tg),
                                Some(ctx_spin),
                                Some(filter_status),
                                Some(collapsed_summary),
                            ) = (
                                filter_entry.upgrade(),
                                regex_tg.upgrade(),
                                case_tg.upgrade(),
                                invert_tg.upgrade(),
                                ctx_spin.upgrade(),
                                filter_status.upgrade(),
                                collapsed_summary.upgrade(),
                            )
                            else {
                                return;
                            };
                            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                            let (Some(expand_btn), Some(output_scrollbar)) =
                                (expand_btn.upgrade(), output_scrollbar.upgrade())
                            else {
                                return;
                            };
                            let q = filter_entry.text().to_string();
                            let full = full_output.borrow();
                            let full_text = full.as_str();
                            #[cfg(anvil_shared_terminal)]
                            let full_text = output_archive
                                .as_deref()
                                .map_or(full_text, |document| document.archive.text.as_str());
                            #[cfg(anvil_shared_terminal)]
                            let archive_filter = output_archive.as_deref().map(|document| {
                                if !filter_enabled.get() {
                                    return Ok(None);
                                }
                                jterm_core::screen_replay::filter_archived_output(
                                    &document.archive,
                                    &q,
                                    regex_tg.is_active(),
                                    case_tg.is_active(),
                                    invert_tg.is_active(),
                                    ctx_spin.value() as usize,
                                )
                            });
                            let filter_raw = || {
                                if filter_enabled.get() {
                                    filter_output_lines(
                                        full.as_str(),
                                        &q,
                                        regex_tg.is_active(),
                                        case_tg.is_active(),
                                        invert_tg.is_active(),
                                        ctx_spin.value() as usize,
                                    )
                                } else {
                                    None
                                }
                            };
                            #[cfg(not(anvil_shared_terminal))]
                            let next_display = filter_raw();
                            #[cfg(anvil_shared_terminal)]
                            let next_display = match &archive_filter {
                                Some(result) => result
                                    .as_ref()
                                    .ok()
                                    .and_then(Option::as_ref)
                                    .map(|doc| doc.text.clone()),
                                None => filter_raw(),
                            };
                            let shown = next_display.as_deref().unwrap_or(full_text);
                            let shown_rows = output_row_count(shown);
                            let full_rows = if next_display.is_none() {
                                shown_rows
                            } else {
                                output_row_count(full_text)
                            };

                            let display_changed =
                                displayed_output.borrow().as_deref() != next_display.as_deref();
                            let generation = if display_changed {
                                advance_displayed_generation(
                                    &displayed_generation,
                                    &visual_rows_cache,
                                )
                            } else {
                                displayed_generation.get()
                            };
                            let present_document = || {
                                #[cfg(anvil_shared_terminal)]
                                if display_changed {
                                    if let (Some(output), Some(original)) =
                                        (&output_document, output_archive.as_deref())
                                    {
                                        let document = archive_filter
                                            .as_ref()
                                            .and_then(|result| result.as_ref().ok())
                                            .and_then(Option::as_ref)
                                            .unwrap_or(&original.archive);
                                        output.present_output(document);
                                        render_stamp.replace(output_render_stamp(
                                            cols,
                                            shown_rows.max(1),
                                            shown_rows.max(1),
                                            generation,
                                        ));
                                    }
                                }
                                (false, false)
                            };
                            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                            let (can_expand, has_private_scroll) = if let Some(output_vte) =
                                output_vte.as_ref().and_then(glib::WeakRef::upgrade)
                            {
                                let effective_cols = effective_render_cols(&output_vte, cols);
                                let shown_visual_rows = cached_output_visual_row_count(
                                    &visual_rows_cache,
                                    shown,
                                    effective_cols,
                                    generation,
                                );
                                let requested_cap = if expanded.get() {
                                    max_expanded_cap
                                } else {
                                    dynamic_viewport_rows.get()
                                };
                                let active_cap =
                                    bounded_finished_viewport_rows(effective_cols, requested_cap);
                                let stamp = output_render_stamp(
                                    effective_cols,
                                    shown_visual_rows,
                                    active_cap,
                                    generation,
                                );
                                if render_stamp.replace(stamp) != stamp {
                                    render_bytes_into_finished_vte(
                                        &output_vte,
                                        shown,
                                        effective_cols,
                                        shown_visual_rows,
                                        active_cap,
                                        capture_rows,
                                        shown_visual_rows <= active_cap,
                                        &render_stamp,
                                    );
                                    let ch = output_vte.char_height() as i32;
                                    if ch > 0 {
                                        let probe_rows =
                                            shown_visual_rows.min(active_cap).clamp(1, 32);
                                        output_vte.set_height_request(finished_vte_height_px(
                                            probe_rows, ch,
                                        ));
                                    }
                                }
                                (
                                    shown_visual_rows > dynamic_viewport_rows.get(),
                                    shown_visual_rows > active_cap,
                                )
                            } else {
                                present_document()
                            };
                            #[cfg(all(
                                anvil_shared_terminal,
                                not(any(anvil_vte_oracle, anvil_legacy_renderer))
                            ))]
                            present_document();
                            let has_query = filter_enabled.get() && !q.trim().is_empty();
                            if has_query {
                                filter_status.set_visible(true);
                                let hidden = full_rows.saturating_sub(shown_rows);
                                if shown.trim().is_empty() {
                                    filter_status.set_text("No matches");
                                    filter_status.add_css_class("block-filter-empty");
                                } else {
                                    filter_status.remove_css_class("block-filter-empty");
                                    filter_status.set_text(&format!(
                                        "{} shown, {} hidden",
                                        line_count_text(shown_rows),
                                        hidden
                                    ));
                                }
                            } else {
                                filter_status.remove_css_class("block-filter-empty");
                                filter_status.set_visible(false);
                            }
                            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                            if output_vte
                                .as_ref()
                                .and_then(glib::WeakRef::upgrade)
                                .is_some()
                            {
                                expand_btn.set_visible(can_expand);
                                output_scrollbar.set_visible(has_private_scroll);
                            }
                            let preview = display_changed.then(|| {
                                if next_display.is_none() {
                                    original_preview.as_ref().clone()
                                } else {
                                    super::fold_preview::from_output(shown)
                                }
                            });
                            set_folded_summary(
                                &collapsed_summary,
                                &collapsed_output_summary(shown_rows, true, image_count),
                                preview.as_deref(),
                            );
                            if display_changed {
                                *displayed_output.borrow_mut() = next_display;
                            }
                        }
                    };
                    let apply = Rc::new(apply);
                    let pending_apply: Rc<RefCell<Option<glib::SourceId>>> =
                        Rc::new(RefCell::new(None));
                    let apply_generation = Rc::new(Cell::new(0_u64));
                    // Option/context/filter-row changes are explicit actions and apply
                    // immediately. They also invalidate a pending keystroke timeout so
                    // an older query can never render over the newer state.
                    let apply_now = {
                        let pending_apply = pending_apply.clone();
                        let apply_generation = apply_generation.clone();
                        let apply = apply.clone();
                        Rc::new(move || {
                            apply_generation.set(apply_generation.get().wrapping_add(1));
                            if let Some(source) = pending_apply.borrow_mut().take() {
                                source.remove();
                            }
                            apply();
                        })
                    };
                    let schedule_apply = {
                        let pending_apply = pending_apply.clone();
                        let apply_generation = apply_generation.clone();
                        let apply = apply.clone();
                        Rc::new(move || {
                            let generation = apply_generation.get().wrapping_add(1);
                            apply_generation.set(generation);
                            if let Some(source) = pending_apply.borrow_mut().take() {
                                source.remove();
                            }

                            let pending_slot = pending_apply.clone();
                            let pending_clear = pending_apply.clone();
                            let apply_generation = apply_generation.clone();
                            let apply = apply.clone();
                            let source = glib::timeout_add_local(
                                FINISHED_OUTPUT_FILTER_DEBOUNCE,
                                move || {
                                    if apply_generation.get() == generation {
                                        // A stale callback must not clear a newer
                                        // timeout stored in the shared slot.
                                        pending_clear.borrow_mut().take();
                                        apply();
                                    }
                                    glib::ControlFlow::Break
                                },
                            );
                            *pending_slot.borrow_mut() = Some(source);
                        })
                    };
                    {
                        let schedule_apply = schedule_apply.clone();
                        filter_entry.connect_search_changed(move |_| schedule_apply());
                    }
                    for tg in [&regex_tg, &case_tg, &invert_tg] {
                        let apply_now = apply_now.clone();
                        tg.connect_toggled(move |_| apply_now());
                    }
                    {
                        let apply_now = apply_now.clone();
                        ctx_spin.connect_value_changed(move |_| apply_now());
                    }
                    {
                        let pending_apply = pending_apply.clone();
                        let apply_generation = apply_generation.clone();
                        filter_entry.connect_destroy(move |_| {
                            apply_generation.set(apply_generation.get().wrapping_add(1));
                            if let Some(source) = pending_apply.borrow_mut().take() {
                                source.remove();
                            }
                        });
                    }

                    Some((filter_row.downgrade(), filter_entry.downgrade(), apply_now))
                })
            };
            let built: Rc<RefCell<Option<FilterRowHandles>>> = Rc::new(RefCell::new(None));
            let content_for_toggle = content.downgrade();
            let cmd_row_for_toggle = cmd_row.downgrade();
            let filter_btn_for_toggle = filter_btn.downgrade();
            let filter_enabled_for_toggle = filter_enabled.clone();
            let set_collapsed_for_filter = set_collapsed.clone();
            let toggle: Rc<dyn Fn()> = Rc::new(move || {
                let (Some(content), Some(cmd_row), Some(filter_btn)) = (
                    content_for_toggle.upgrade(),
                    cmd_row_for_toggle.upgrade(),
                    filter_btn_for_toggle.upgrade(),
                ) else {
                    return;
                };
                if built.borrow().is_none() {
                    let result = cmd_row
                        .next_sibling()
                        .and_downcast::<gtk::Box>()
                        .filter(|row| row.has_css_class("chat-result-card"));
                    let parent = result.as_ref().unwrap_or(&content);
                    let anchor = cmd_row
                        .parent()
                        .filter(|parent| parent.has_css_class("block-reference-header"))
                        .or_else(|| result.as_ref().and_then(|row| row.first_child()))
                        .unwrap_or_else(|| cmd_row.clone().upcast::<gtk::Widget>());
                    let handles = build_filter_row(parent, &anchor);
                    *built.borrow_mut() = handles;
                }
                let built = built.borrow();
                let Some((row, entry, apply_now)) = built.as_ref() else {
                    return;
                };
                let (Some(row), Some(entry)) = (row.upgrade(), entry.upgrade()) else {
                    return;
                };
                let show = !row.is_visible();
                row.set_visible(show);
                filter_enabled_for_toggle.set(show);
                if show {
                    set_collapsed_for_filter(false);
                    filter_btn.add_css_class("block-action-active");
                    entry.grab_focus();
                } else {
                    filter_btn.remove_css_class("block-action-active");
                }
                apply_now();
            });
            let toggle_for_button = toggle.clone();
            filter_btn.connect_clicked(move |_| toggle_for_button());
            toggle
        };

        if chat {
            // Keep status, output, fold previews and images inside one result
            // bubble. Their existing widgets remain the action/find targets.
            content.remove(&cmd_row);
            let result = gtk::Box::new(Orientation::Vertical, 0);
            result.add_css_class("chat-result-card");
            result.set_hexpand(true);
            result.set_overflow(gtk::Overflow::Hidden);
            while let Some(child) = content.first_child() {
                content.remove(&child);
                result.append(&child);
            }
            // A real shell role is its own message header, not another
            // nonshrinking item in the compact metadata/action row.
            result.prepend(&crate::workspace_conversation::role_header(
                jterm_core::reference_conversation::Role::Shell,
                "Shell",
                None,
            ));
            content.append(&cmd_row);
            content.append(&result);
        } else if reference_block {
            super::block_reference::decorate_finished(super::block_reference::FinishedChrome {
                outer: &outer,
                content: &content,
                header: &header_row,
                command: &cmd_row,
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                command_vte: command_vte.as_ref(),
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                command_text: cmd,
                metadata: &metadata,
                status,
                duration_ms,
                cwd,
                more: &more,
                actions: &action_box,
                collapse: &collapse_btn,
            });
            // Forge keeps range review as a compact pill at the card's leading
            // edge rather than a full-width shelf; the action is unchanged.
            review_shelf.set_halign(gtk::Align::Start);
            review_btn.set_hexpand(false);
            // Forge offers no separate clear control: Esc ends the selection.
            clear_review_btn.set_visible(false);
        }

        FinishedBlock {
            id,
            is_background,
            widget: outer,
            content,
            virtualized_height: Rc::new(Cell::new(estimated_finished_block_height(
                config,
                if reference_block && !has_output {
                    0
                } else {
                    estimated_visible_rows
                },
            ))),
            virtualized: Rc::new(Cell::new(false)),
            compact: Rc::new(Cell::new(config.block_compact)),
            prompt_text: prompt.to_string(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            command_vte,
            #[cfg(anvil_shared_terminal)]
            command_document,
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            output_vte,
            #[cfg(anvil_shared_terminal)]
            output_document,
            #[cfg(anvil_shared_terminal)]
            output_document_height: Rc::new(Cell::new(0)),
            output_scrollbar,
            full_output,
            displayed_output,
            stripped_output: Rc::new(RefCell::new(stripped_output)),
            cmd_text: cmd.to_string(),
            copy_cmd_btn,
            copy_output_btn,
            rerun_btn,
            review_btn,
            details_btn,
            filter_btn,
            clear_review_btn,
            review_shelf,
            header_row,
            action_box,
            more_btn: more,
            selection_hint,
            selection_hint_steady: Rc::new(RefCell::new(String::new())),
            selection_feedback_generation: Rc::new(Cell::new(0)),
            toggle_collapsed,
            collapsed_state,
            toggle_filter,
            filter_prompt,
            jump_bottom_btn,
            bookmark_star,
            lifecycle_chip,
            output_notice,
            output_head_dropped,
            status_icon,
            cols,
            viewport_cap,
            dynamic_viewport_rows,
            render_stamp,
            visual_rows_cache,
            displayed_generation,
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            command_bytes: cmd_bytes,
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            command_render_cols,
            command_base_rows: cmd_rows,
            capture_rows,
            max_expanded_cap,
            output_rows,
            expanded,
            expand_btn,
            output_scrollable: uses_output_vte && output_scrollable,
            long_output,
            estimated_retained_bytes,
        }
    }

    pub(crate) const fn estimated_retained_bytes(&self) -> usize {
        self.estimated_retained_bytes
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Scroll this block's command edge or output edge into the outer history
    /// canvas. The child VTEs never own this navigation.
    pub(crate) fn scroll_to_edge(&self, outer: &gtk::ScrolledWindow, bottom: bool) {
        Self::scroll_finished_widget_to_edge(&self.widget, outer, bottom);
    }

    fn scroll_finished_widget_to_edge(
        widget: &gtk::Box,
        outer: &gtk::ScrolledWindow,
        bottom: bool,
    ) {
        let widget = widget.clone();
        let outer = outer.clone();
        glib::idle_add_local_once(move || {
            let Some(bounds) = widget.compute_bounds(&outer) else {
                return;
            };
            let adj = outer.vadjustment();
            let target = block_edge_scroll_target(
                adj.value(),
                bounds.y() as f64,
                bounds.height() as f64,
                adj.page_size(),
                adj.lower(),
                adj.upper(),
                bottom,
            );
            adj.set_value(target);
        });
    }

    /// Re-render a mapped snapshot when pane height, width, or filter text
    /// changes. Width is part of the stamp because VTE follows its allocation
    /// below the recorded columns; ignoring it causes the narrow-pane two-frame
    /// height oscillation this method is designed to prevent.
    /// Park this card as a fixed-height placeholder, or restore it.
    ///
    /// Virtualizing hides the card's *contents* while the card itself stays in
    /// the document at the height it last really occupied. Hiding the card
    /// outright instead — which is what this used to do — drops its height to
    /// zero, so the history's scroll `upper` moves every time a block crosses
    /// the viewport edge: the page shifts under the reader, the follow-bottom
    /// pin chases it, and blocks flip in and out. Returns the height the card
    /// now claims, so the caller can keep its virtualization metadata in step.
    pub(crate) fn set_virtualized(&self, virtualized: bool) -> i32 {
        self.set_virtualized_with_measurement(virtualized, true)
    }

    /// Density switches have already translated the saved height before GTK
    /// allocates the new margins. Immediate visibility reconciliation must not
    /// sample the still-old allocation back over that new model.
    pub(crate) fn set_virtualized_preserving_height(&self, virtualized: bool) -> i32 {
        self.set_virtualized_with_measurement(virtualized, false)
    }

    fn set_virtualized_with_measurement(&self, virtualized: bool, measure_allocation: bool) -> i32 {
        if self.virtualized.replace(virtualized) == virtualized {
            return self.virtualized_height.get().max(1);
        }
        if virtualized {
            let allocated = self.widget.height();
            if measure_allocation && allocated > 1 {
                self.virtualized_height.set(allocated);
            }
            let height = self.virtualized_height.get().max(1);
            self.widget.set_height_request(height);
            self.content.set_visible(false);
            height
        } else {
            self.content.set_visible(true);
            self.widget.set_height_request(-1);
            self.virtualized_height.get().max(1)
        }
    }

    /// Adopt a fold-state estimate before GTK allocates the changed contents.
    /// Keep the parked widget and its saved placeholder in the same geometry
    /// as the document; visible cards converge to measured height after layout.
    pub(crate) fn set_placeholder_height(&self, height: i32) -> i32 {
        self.remember_allocated_height(height)
    }

    /// Save a raw card height, already including Chat chrome when measured.
    pub(crate) fn remember_allocated_height(&self, height: i32) -> i32 {
        let height = height.max(1);
        self.virtualized_height.set(height);
        if self.virtualized.get() {
            self.widget.set_height_request(height);
        }
        height
    }

    /// Whether this card's output is currently folded away.
    pub(crate) fn is_output_collapsed(&self) -> bool {
        self.collapsed_state.get()
    }

    /// Fold or unfold this card's output, reporting whether anything moved.
    ///
    /// The pane uses the answer to skip the layout pass entirely when a bulk
    /// collapse found nothing to do. A card with neither output nor images
    /// cannot fold, so the toggle no-ops there and the report stays honest.
    pub(crate) fn set_collapsed(&self, collapsed: bool) -> bool {
        if self.is_output_collapsed() == collapsed {
            return false;
        }
        (self.toggle_collapsed)();
        self.is_output_collapsed() == collapsed
    }

    /// Mark, or unmark, this card as carrying a completion nobody vouched for.
    ///
    /// Takes the notice as well as the health because the two backing record
    /// types word it from different evidence; the chip's own word comes from
    /// the vocabulary Unified's status line uses, so one record cannot be
    /// described two ways depending on which mode is showing it.
    pub(crate) fn set_lifecycle(&self, health: BlockLifecycleHealth, notice: Option<&str>) {
        // A background block has no command to have completed, and its header
        // already says what it is.
        let badge = super::unified_chrome::lifecycle_badge(health).filter(|_| !self.is_background);
        match badge {
            Some(badge) => {
                self.lifecycle_chip.set_text(badge);
                self.lifecycle_chip.set_tooltip_text(notice);
                self.lifecycle_chip
                    .update_property(&[gtk::accessible::Property::Label(notice.unwrap_or(badge))]);
                self.lifecycle_chip.set_visible(true);
            }
            None => {
                self.lifecycle_chip.set_visible(false);
                self.lifecycle_chip.set_tooltip_text(None);
            }
        }
    }

    /// Say above the output that its beginning is gone: the capture ring
    /// dropped its front, or the finish replay evicted its oldest history.
    /// Without it the surviving tail reads as the command's whole transcript.
    /// A collapsed card shows the notice again when it is unfolded.
    pub(crate) fn output_head_dropped(&self) -> bool {
        self.output_head_dropped.get()
    }

    pub(crate) fn set_output_head_dropped(&self, dropped: bool) {
        self.output_head_dropped.set(dropped);
        let has_output = !self.full_output.borrow().trim().is_empty();
        self.output_notice
            .set_visible(dropped && has_output && !self.collapsed_state.get());
    }

    /// Switch this card between the normal and compact densities in place and
    /// return the height its virtualization placeholder must contribute.
    pub(crate) fn set_compact(&self, compact: bool) -> i32 {
        if self.widget.has_css_class("block-reference-card") {
            // V2 uses fixed shared card rhythm; old density chrome must not
            // rewrite margins or a parked document height on this renderer.
            self.compact.set(compact);
            return self.virtualized_height.get().max(1);
        }
        let previous = self.compact.replace(compact);
        if previous != compact {
            let delta = finished_card_vchrome_px(compact)
                .saturating_sub(finished_card_vchrome_px(previous));
            let height = self.virtualized_height.get().saturating_add(delta).max(1);
            self.virtualized_height.set(height);
            if self.virtualized.get() {
                self.widget.set_height_request(height);
            }
        }
        apply_card_density(&self.widget, compact);
        apply_header_density(&self.header_row, compact);
        self.virtualized_height.get().max(1)
    }

    pub(super) fn command_surface(&self) -> Option<super::text_surface::TerminalTextSurface> {
        use super::text_surface::TerminalTextSurface;
        #[cfg(anvil_shared_terminal)]
        if let Some(command) = &self.command_document {
            return Some(TerminalTextSurface::Document(command.widget().clone()));
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            self.command_vte
                .as_ref()
                .cloned()
                .map(TerminalTextSurface::Native)
        }
        #[cfg(all(
            anvil_shared_terminal,
            not(any(anvil_vte_oracle, anvil_legacy_renderer))
        ))]
        {
            None
        }
    }

    pub(super) fn output_surface(&self) -> super::text_surface::TerminalTextSurface {
        use super::text_surface::TerminalTextSurface;
        #[cfg(anvil_shared_terminal)]
        if let Some(output) = &self.output_document {
            return TerminalTextSurface::Document(output.text().widget().clone());
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            TerminalTextSurface::Native(
                self.output_vte
                    .as_ref()
                    .expect("completed output surface")
                    .clone(),
            )
        }
        #[cfg(all(
            anvil_shared_terminal,
            not(any(anvil_vte_oracle, anvil_legacy_renderer))
        ))]
        {
            panic!("a shared completed card must own its output document")
        }
    }

    #[cfg(all(test, anvil_vte_oracle))]
    pub(crate) fn output_vte_for_test(&self) -> &vte4::Terminal {
        self.output_vte
            .as_ref()
            .expect("test requires a native output surface")
    }

    #[cfg(anvil_shared_terminal)]
    fn refit_output_document_height(&self) -> Option<i32> {
        let width = self.widget.width();
        if !self.content.is_mapped() || width <= 0 {
            return None;
        }
        let output = self.output_document.as_ref()?;
        let page = self
            .widget
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .map(|scroll| {
                super::chat::canvas_height(&scroll)
                    .map_or_else(|| scroll.vadjustment().page_size(), f64::from)
            });
        output.refit(
            page,
            super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS,
        );
        let (_, height, ..) = self.widget.measure(Orientation::Vertical, width);
        if height > 0 && self.output_document_height.replace(height) != height {
            Some(height)
        } else {
            None
        }
    }

    #[cfg(all(test, anvil_vte_oracle))]
    pub(crate) fn command_vte_for_test(&self) -> &vte4::Terminal {
        self.command_vte
            .as_ref()
            .expect("test requires a command card")
    }

    /// What this card's output VTE currently holds.
    ///
    /// A find pass records this value per surface. If it changes before the
    /// pass navigates, a reset/re-window has invalidated the native cursor that
    /// pass was stepping from, so the caller must rebuild the search.
    pub(crate) fn render_stamp(&self) -> RenderStamp {
        self.render_stamp.get()
    }

    /// Identity of the latest output render, including equal-stamp re-feeds.
    pub(crate) fn render_revision(&self) -> u64 {
        self.render_stamp.revision()
    }

    /// A queued output replay not yet observed at VTE's contents-change boundary.
    pub(crate) fn pending_render_revision(&self) -> Option<u64> {
        self.render_stamp.pending_revision()
    }

    /// Re-fit this block's output to the pane's current geometry.
    ///
    /// The cap comes from the pane the block hangs in, not from a value the
    /// caller computed against the live input cell — see
    /// [`fitted_output_rows_for_viewport`]. Virtualized (unmapped) cards are
    /// left alone; their own `connect_map` handler fits them on the way back in.
    pub(crate) fn refit_output_to_viewport(&self) -> Option<i32> {
        #[cfg(all(
            anvil_shared_terminal,
            not(any(anvil_vte_oracle, anvil_legacy_renderer))
        ))]
        {
            self.refit_output_document_height()
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            #[cfg(anvil_shared_terminal)]
            if self.output_document.is_some() {
                return self.refit_output_document_height();
            }
            let output_vte = self.output_vte.as_ref()?;
            #[cfg(test)]
            super::alt_screen::trace_find_render(
                &format!("output-refit-entry stamp={:?}", self.render_stamp()),
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                output_vte,
            );
            // This method is called for every retained block on a pane resize.
            // Reject parked cards before borrowing their output or counting visual
            // rows: `connect_map` recomputes the cap when a card becomes visible,
            // while scanning an off-screen transcript cannot affect this frame.
            if !output_vte.is_mapped() {
                return None;
            }
            let cell_height = (output_vte.char_height() as i32).max(1);
            let effective_cols = effective_render_cols(output_vte, self.cols);
            let full = self.full_output.borrow();
            let displayed = self.displayed_output.borrow();
            let text = displayed.as_deref().unwrap_or(full.as_str());
            let output_rows = cached_output_visual_row_count(
                &self.visual_rows_cache,
                text,
                effective_cols,
                self.displayed_generation.get(),
            );
            let fitted_rows = bounded_finished_viewport_rows(
                effective_cols,
                fitted_output_rows_for_widget(output_vte, self.viewport_cap, output_rows),
            );
            let generation = self.displayed_generation.get();
            let (last_cols, ..) = self.render_stamp.get();
            let geometry_changed =
                last_cols != effective_cols || self.dynamic_viewport_rows.get() != fitted_rows;
            let command_effective_cols = self.command_vte.as_ref().map_or(self.cols, |terminal| {
                effective_render_cols(terminal, self.cols)
            });
            let command_needs_refit = self.command_vte.as_ref().filter(|terminal| {
                terminal.is_mapped() && self.command_render_cols.get() != command_effective_cols
            });
            if !geometry_changed && command_needs_refit.is_none() {
                return None;
            }

            self.dynamic_viewport_rows.set(fitted_rows);
            // Pane sizing is authoritative over a manual expansion: a block expanded
            // for the old geometry must not outlive it.
            if self.expanded.replace(false) {
                set_output_action_label(&self.expand_btn, "Expand block");
            }
            self.expand_btn.set_visible(output_rows > fitted_rows);
            let stamp = output_render_stamp(effective_cols, output_rows, fitted_rows, generation);
            let visible_rows = snapshot_visible_rows(output_rows, fitted_rows);
            // Only re-feed when this pass would actually draw something different.
            // A cap that changed without changing the rows on screen (the layout's
            // first fitted pass over a short block always does this) leaves the
            // snapshot as it is: re-feeding it in the same main-loop iteration as the
            // map-time render is what made block output appear twice.
            let previous_stamp = self.render_stamp.replace(stamp);
            #[cfg(test)]
            super::alt_screen::trace_find_render(
                &format!("output-refit stamp={previous_stamp:?} -> {stamp:?}"),
                #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                output_vte,
            );
            if previous_stamp != stamp {
                // Same columns and same displayed generation means VTE already
                // holds exactly these bytes wrapped exactly this way; only the
                // number of rows on screen moved. Re-window it instead of resetting
                // and re-parsing the transcript.
                if !stamp_change_needs_refeed(previous_stamp, stamp) {
                    rewindow_finished_vte(
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        output_vte,
                        effective_cols,
                        visible_rows,
                        self.capture_rows.max(output_rows),
                        (output_rows <= fitted_rows).then_some(fitted_rows),
                    );
                } else {
                    render_bytes_into_finished_vte(
                        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
                        output_vte,
                        text,
                        effective_cols,
                        output_rows,
                        fitted_rows,
                        self.capture_rows,
                        output_rows <= fitted_rows,
                        &self.render_stamp,
                    );
                }
            }
            output_vte.set_height_request(finished_vte_height_px(visible_rows, cell_height));
            self.output_scrollbar.set_visible(output_rows > fitted_rows);
            output_vte.queue_allocate();

            let command_text = String::from_utf8_lossy(self.command_bytes.as_slice());
            let unbounded_command_rows = if self.is_background {
                0
            } else {
                output_visual_row_count(&command_text, command_effective_cols)
                    .max(self.command_base_rows)
            };
            let (bounded_command_cols, bounded_command_rows, command_scrollback) =
                bounded_finished_vte_geometry(
                    command_effective_cols,
                    unbounded_command_rows.max(1),
                    0,
                );
            if let Some(terminal) = command_needs_refit {
                self.command_render_cols.set(bounded_command_cols);
                terminal.set_size(bounded_command_cols, bounded_command_rows);
                terminal.set_scrollback_lines(command_scrollback);
                terminal.reset(true, true);
                terminal.set_size(bounded_command_cols, bounded_command_rows);
                terminal.set_scrollback_lines(command_scrollback);
                feed_snapshot_bytes(terminal, self.command_bytes.as_slice());
                settle_finished_terminal_after_feed(
                    terminal,
                    bounded_command_rows,
                    bounded_command_rows,
                );
                terminal
                    .set_height_request(finished_vte_height_px(bounded_command_rows, cell_height));
            }

            let command_height_rows = if self.is_background {
                0
            } else {
                bounded_command_rows
            };
            if self.widget.has_css_class("block-reference-card") {
                return Some(super::block_reference::estimated_height(
                    cell_height,
                    command_height_rows,
                    if text.trim().is_empty() {
                        0
                    } else {
                        visible_rows
                    },
                ));
            }
            let rows_for_height = visible_rows
                .saturating_add(if self.widget.has_css_class("chat-turn") {
                    2
                } else {
                    3
                })
                .saturating_add(command_height_rows.saturating_sub(1));
            Some(
                finished_card_refit_height(rows_for_height, cell_height, self.compact.get())
                    .saturating_add(if self.widget.has_css_class("chat-turn") {
                        if self.is_background {
                            36
                        } else {
                            CHAT_CARD_EXTRA_VCHROME_PX
                        }
                    } else {
                        0
                    }),
            )
        }
    }

    /// Give a long block first refusal on wheel events while the pointer is over
    /// either its output or its scrollbar. Only hand off to the outer history
    /// canvas after the inner adjustment reaches the requested boundary.
    /// `debouncer` records the user's scroll intent for wheel motion this card
    /// hands on to the history — see [`ScrollDebouncer::record_wheel_intent`].
    pub(crate) fn connect_scroll_forwarding(
        &self,
        outer: &gtk::ScrolledWindow,
        debouncer: &ScrollDebouncer,
    ) {
        // The button belongs to this FinishedBlock. Capturing `self.clone()`
        // here forms button -> signal closure -> FinishedBlock -> button/VTE;
        // weak widget handles keep eviction and pane teardown reclaimable.
        let widget_for_jump = self.widget.downgrade();
        let outer_for_jump = outer.downgrade();
        #[cfg(anvil_shared_terminal)]
        let adjustment_for_jump = self
            .output_document
            .as_ref()
            .map(|output| output.adjustment().downgrade());
        self.jump_bottom_btn.connect_clicked(move |_| {
            let (Some(widget), Some(outer)) = (widget_for_jump.upgrade(), outer_for_jump.upgrade())
            else {
                return;
            };
            #[cfg(anvil_shared_terminal)]
            if let Some(adj) = adjustment_for_jump
                .as_ref()
                .and_then(glib::WeakRef::upgrade)
            {
                let target = (adj.upper() - adj.page_size()).max(adj.lower());
                if target > adj.lower() + f64::EPSILON {
                    adj.set_value(target);
                    return;
                }
            }
            FinishedBlock::scroll_finished_widget_to_edge(&widget, &outer, true);
        });

        let command_scroll =
            gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        command_scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        debouncer.watch_gesture(&command_scroll, outer);
        let outer_for_command = outer.downgrade();
        let controller_for_command = debouncer.clone();
        command_scroll.connect_scroll(move |controller, _, dy| {
            let Some(outer) = outer_for_command.upgrade() else {
                return glib::Propagation::Proceed;
            };
            controller_for_command.scroll_wheel(
                &outer,
                dy,
                controller.unit() == gtk::gdk::ScrollUnit::Surface,
            );
            glib::Propagation::Stop
        });
        if let Some(surface) = self.command_surface() {
            surface.widget().add_controller(command_scroll);
        }

        #[cfg(anvil_shared_terminal)]
        if let Some(output) = &self.output_document {
            let page = super::chat::canvas_height(outer)
                .map_or_else(|| outer.vadjustment().page_size(), f64::from);
            output.refit(
                Some(page),
                super::MIN_INPUT_ROWS as i64 + FINISHED_BLOCK_NON_OUTPUT_ROWS,
            );
            let targets = [output.widget(), self.output_scrollbar.upcast_ref()];
            for target in targets {
                let wheel =
                    gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
                wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
                debouncer.watch_gesture(&wheel, outer);
                let outer = outer.downgrade();
                let inner = output.adjustment().downgrade();
                let debouncer = debouncer.clone();
                wheel.connect_scroll(move |event, _, dy| {
                    let (Some(outer), Some(inner)) = (outer.upgrade(), inner.upgrade()) else {
                        return glib::Propagation::Proceed;
                    };
                    let surface = event.unit() == gtk::gdk::ScrollUnit::Surface;
                    let remaining = jterm_gtk_view::scroll_finished_output(&inner, dy, surface);
                    if remaining != 0.0 {
                        debouncer.scroll_wheel(&outer, remaining, surface);
                    }
                    glib::Propagation::Stop
                });
                target.add_controller(wheel);
            }
        }

        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            let Some(output_vte) = &self.output_vte else {
                return;
            };

            let targets: [gtk::Widget; 2] = [
                output_vte.clone().upcast(),
                self.output_scrollbar.clone().upcast(),
            ];
            for target in targets {
                let scroll_ctrl =
                    gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
                // Capture before VTE and the ancestor ScrolledWindow can both react
                // to the same event. Slider dragging is a pointer gesture and stays
                // native to gtk::Scrollbar.
                scroll_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
                let vte = output_vte.downgrade();
                let outer_for_vte = outer.downgrade();
                let debouncer = debouncer.clone();
                debouncer.watch_gesture(&scroll_ctrl, outer);
                scroll_ctrl.connect_scroll(move |controller, _dx, dy| {
                    let mut remaining = dy;
                    let (Some(vte), Some(outer_for_vte)) = (vte.upgrade(), outer_for_vte.upgrade())
                    else {
                        return glib::Propagation::Proceed;
                    };
                    if let Some(inner_adj) = vte.vadjustment() {
                        remaining = scroll_adjustment_by_input(
                            &inner_adj,
                            dy,
                            controller.unit() == gtk::gdk::ScrollUnit::Surface,
                            vte.char_height() as f64,
                        );
                        if remaining == 0.0 {
                            return glib::Propagation::Stop;
                        }
                    }
                    debouncer.scroll_wheel(
                        &outer_for_vte,
                        remaining,
                        controller.unit() == gtk::gdk::ScrollUnit::Surface,
                    );
                    glib::Propagation::Stop
                });
                target.add_controller(scroll_ctrl);
            }
        }
    }

    /// Wire the hover quick-action buttons (copy command, copy output, recall).
    /// Kept separate from construction because handlers need the clipboard, PTY,
    /// shell input state, and active block, which only the owning `TermView` has.
    // These arguments are the distinct shared state cells captured by GTK
    // callbacks; grouping them would only hide the ownership contract.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn connect_actions(
        &self,
        verified_submission: &super::VerifiedSubmissionCtx,
        bracketed_paste: &Rc<Cell<bool>>,
        active: &Rc<RefCell<ActiveBlock>>,
    ) {
        self.filter_prompt
            .set(Some(&active.borrow().focus_widget()));
        let cmd_for_copy = self.cmd_text.clone();
        let feedback = ButtonFeedback::new(&self.copy_cmd_btn);
        self.copy_cmd_btn.connect_clicked(move |btn| {
            btn.clipboard().set_text(&cmd_for_copy);
            feedback.flash(btn, "emblem-ok-symbolic", "Command copied");
        });

        // Copies what the card is showing: the whole transcript normally, and
        // the filtered lines while a filter is on. Copying the full transcript
        // out of a filtered card is the one thing nobody asks for — filtering
        // is how you decide what to copy — and it arrives with no sign that the
        // clipboard holds more than the screen does.
        //
        // `try_borrow`: the filter's own apply closure holds this mutably while
        // it re-renders, on the same main loop. Falling back to the full
        // transcript there copies a superset, never a wrong block.
        let full_output_for_copy = self.full_output.clone();
        let displayed_output_for_copy = self.displayed_output.clone();
        let stripped_output_for_copy = self.stripped_output.clone();
        #[cfg(anvil_shared_terminal)]
        let document_output = self.output_document.is_some();
        #[cfg(not(anvil_shared_terminal))]
        let document_output = false;
        let feedback = ButtonFeedback::new(&self.copy_output_btn);
        self.copy_output_btn.connect_clicked(move |btn| {
            let displayed = displayed_output_for_copy.try_borrow().ok();
            let filtered = displayed
                .as_ref()
                .and_then(|displayed| displayed.as_deref())
                .map(|text| {
                    if document_output {
                        text.to_owned()
                    } else {
                        strip_ansi(text)
                    }
                });
            let (text, label) = match filtered {
                Some(text) => (text, "Filtered output copied"),
                None => (
                    stripped_output_for_copy
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| strip_ansi(&full_output_for_copy.borrow())),
                    "Output copied",
                ),
            };
            btn.clipboard().set_text(&text);
            feedback.flash(btn, "emblem-ok-symbolic", label);
        });

        let verified_submission_for_rerun = verified_submission.clone();
        let bracketed_paste_for_rerun = bracketed_paste.clone();
        let active_for_rerun = active.clone();
        let cmd_for_rerun = self.cmd_text.clone();
        let feedback = ButtonFeedback::new(&self.rerun_btn);
        self.rerun_btn.connect_clicked(move |btn| {
            let recall_is_lossless = super::selected_command_recall_is_lossless(
                &cmd_for_rerun,
                bracketed_paste_for_rerun.get(),
            );
            if verified_submission_for_rerun
                .try_recall_command(&cmd_for_rerun, bracketed_paste_for_rerun.get())
            {
                active_for_rerun.borrow().grab_focus();
                feedback.flash(btn, "emblem-ok-symbolic", "Command inserted");
            } else if !recall_is_lossless {
                feedback.flash(
                    btn,
                    "dialog-warning-symbolic",
                    "Bracketed paste required for multiline command",
                );
            } else {
                feedback.flash(
                    btn,
                    "dialog-warning-symbolic",
                    "Wait for an editable prompt",
                );
            }
        });
    }
}

// ─── ActiveBlock ──────────────────────────────────────────────────────────────

/// The live area: a single persistent input-enabled VTE pinned to the viewport
/// height (anvil model). The shell's prompt, the user's typing, and command
/// output all render natively in this one VTE. When a command finishes, its
/// accumulated output (`raw_output`) is snapshotted into a styled FinishedBlock
/// stacked above this card.
#[derive(Clone)]
pub(super) enum ActiveSurface {
    #[cfg(anvil_shared_terminal)]
    Shared(Rc<super::shared_active::SharedActiveTerminal>),
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    Legacy(Terminal),
}

pub(crate) struct ActiveBlock {
    pub(crate) widget: gtk::Box,
    pub(super) surface: ActiveSurface,
    /// The measured wrapper around the live VTE. It carries the terminal's
    /// requested pixel size — see `ActiveBlock::set_live_geometry`, which
    /// keeps the grid at the full viewport while the card shows less.
    vte_overlay: gtk::Overlay,
    /// Sole measured child of the clip: its height IS the live card's height.
    live_spacer: gtk::Box,
    /// The clip itself; its allocated width is the space the terminal may use.
    live_clip: gtk::Overlay,
    pub(super) resize_surface: super::resize_presentation::ResizeSurface,
    /// Last applied `(width_px, grid_px, visible_px)`, so a layout pass that
    /// changes nothing does not queue a resize.
    live_geometry: Cell<(i32, i32, i32)>,
    /// Stable pane canvas for v2's physical grid. The clip may change seats;
    /// neither input/output insets nor content height may resize the child.
    /// High-water row extent of the command in flight. Monotone within one
    /// command so a `\r` progress bar, an `ESC[1A` redraw or a mid-command
    /// `clear` can never make the card shrink under the output already on
    /// screen. `reset_active` — the single funnel every reset path uses —
    /// clears it for the next command.
    live_extent_rows: Rc<Cell<i64>>,
    /// Cursor row this command's output started from. Paired with
    /// `live_extent_rows` so both are re-based by the same reset funnel.
    /// Lowest ring row the prompt drew on, and the highest the cursor has
    /// reached since. Both are `cursor_position()` readings, so they are in
    /// one coordinate system by construction — which the live adjustment is
    /// not, and neither is a literal zero: `vte.reset()` does not rewind
    /// VTE's absolute row counter (`Ring::reset` returns `m_end` unchanged),
    /// so rows keep climbing for the life of the pane.
    live_cursor_origin: Rc<Cell<Option<i64>>>,
    live_cursor_high: Rc<Cell<i64>>,
    /// `preserve_live_scrollback` as it stands now (`reload_config` writes it).
    /// It decides where the prompt lives inside the live grid, which is what
    /// the compact-card layout has to know: with the default reset the prompt
    /// starts at the top of a freshly cleared screen, so the card can show the
    /// grid's first rows and grow into whatever the shell drew below the input.
    /// When the previous command's output is deliberately kept, the prompt is
    /// at the *bottom* of the ring instead, so the grid stays pinned to the
    /// card exactly as it was before.
    preserve_live_scrollback: Cell<bool>,
    /// Pass-through, non-measuring surface for small live widgets. The VTE
    /// remains the overlay's measured child, so the organism never changes
    /// the terminal grid or steals input.
    pub(crate) live_organism_surface: gtk::Fixed,
    /// Probe-addressed Kitty image layer used by Unified mode. Added before
    /// the organism surface so inline assistant UI always remains readable.
    /// Hidden in Block mode, whose images move into finished cards instead.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(crate) unified_image_surface: gtk::Fixed,
    /// Pass-through, non-measuring chrome overlay used only by Unified mode.
    /// It exists (hidden) in Block mode so the widget tree stays mode-neutral.
    pub(crate) unified_chrome_surface: gtk::DrawingArea,
    /// Overlay scrollbar for a still-running command. It is painted above the
    /// organism surface and therefore remains reachable at every pane width.
    pub(crate) live_scrollbar: gtk::Scrollbar,
    /// Feature-requested visibility. Alternate-screen applications suppress
    /// it without allowing stale pre-TUI coordinates to reappear on exit.
    live_organism_visible: Cell<bool>,
    live_organism_alt_screen: Cell<bool>,
    /// Raw output bytes accumulated during CollectingOutput (anvil's
    /// `out_buf`). Engine-owned shared state constructed in `TermView::new`:
    /// the reader engine appends, clears, and snapshots it directly; this
    /// clone exists only so live-find can read it ([`Self::output_text`]).
    pub(crate) raw_output: Rc<RefCell<VecDeque<u8>>>,
}

/// Retain only the newest `limit` bytes without repeatedly shifting the whole
/// retained buffer. A `VecDeque` makes long-running output proportional to the
/// new bytes discarded instead of copying the full multi-megabyte tail for
/// every PTY chunk.
///
/// Returns whether any byte of the stream failed to survive this append. The
/// retained tail cannot reveal that on its own, so a consumer that snapshots
/// the tail must accumulate this to report the stream truthfully.
#[must_use]
pub(super) fn append_bounded_output(buffer: &mut VecDeque<u8>, bytes: &[u8], limit: usize) -> bool {
    if limit == 0 {
        let dropped = !buffer.is_empty() || !bytes.is_empty();
        buffer.clear();
        return dropped;
    }
    if bytes.len() >= limit {
        let dropped = !buffer.is_empty() || bytes.len() > limit;
        buffer.clear();
        buffer.extend(bytes[bytes.len() - limit..].iter().copied());
        return dropped;
    }
    let overflow = buffer
        .len()
        .saturating_add(bytes.len())
        .saturating_sub(limit);
    if overflow > 0 {
        buffer.drain(..overflow);
    }
    buffer.extend(bytes.iter().copied());
    overflow > 0
}

/// GTK4 allocates a widget's CSS box but reports content coordinates to VTE.
/// Reserve those insets once in the enclosing clip and grid request. Otherwise
/// the final row extends past a clip sized only as `rows * char_height`.
#[allow(deprecated)] // GTK4 has no replacement getters for the computed CSS box.
#[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
pub(super) fn terminal_vertical_insets(vte: &Terminal) -> i32 {
    let style = vte.style_context();
    let padding = style.padding();
    let border = style.border();
    let margin = style.margin();
    (i32::from(padding.top())
        + i32::from(padding.bottom())
        + i32::from(border.top())
        + i32::from(border.bottom())
        + i32::from(margin.top())
        + i32::from(margin.bottom())
        + vte.margin_top()
        + vte.margin_bottom())
    .max(0)
}

// Keep a stable rail budget as scrollback appears. Tiny clips give their
// available width to the terminal before making the rail interactive.
fn live_width_budget(available: i32, minimum: i32, gutter: i32) -> (i32, i32) {
    let available = available.max(0);
    let gutter = gutter.max(0);
    if available.saturating_sub(gutter) >= minimum.max(1) {
        (available - gutter, gutter)
    } else {
        (available, 0)
    }
}

fn sync_live_scrollbar_width(scrollbar: &gtk::Scrollbar, available: i32, minimum: i32) -> i32 {
    scrollbar.set_visible(true);
    let natural = scrollbar.measure(Orientation::Horizontal, -1).1;
    let (width, gutter) = live_width_budget(available, minimum, natural);
    let adjustment = scrollbar.adjustment();
    let interactive = gutter > 0
        && adjustment.upper() - adjustment.lower() > adjustment.page_size() + f64::EPSILON;
    scrollbar.set_opacity(if interactive { 1.0 } else { 0.0 });
    scrollbar.set_can_target(interactive);
    scrollbar.set_can_focus(interactive);
    scrollbar.update_state(&[gtk::accessible::State::Hidden(!interactive)]);
    width
}

fn live_rows_height_px(cell_h: i32, rows: i64, insets: i32) -> i32 {
    (rows.clamp(1, i32::MAX as i64) as i32)
        .saturating_mul(cell_h.max(1))
        .saturating_add(insets.max(0))
}

#[cfg(anvil_shared_terminal)]
fn shared_visible_rows(
    state: BlockState,
    rows: i64,
    preserve_scrollback: bool,
    force_full: bool,
    high_water: &Cell<i64>,
    drawn_rows: impl FnOnce() -> i64,
) -> i64 {
    // Do not capture a frame just to discard its extent on a full grid.
    if preserve_scrollback
        || matches!(
            state,
            BlockState::Idle | BlockState::RawFallback | BlockState::AltScreen
        )
    {
        return rows;
    }
    let drawn = drawn_rows();
    if matches!(
        state,
        BlockState::CollectingOutput | BlockState::PostCommand
    ) {
        // A temporary full card must still record growth for later layouts.
        let extent = drawn.max(high_water.get());
        high_water.set(extent);
        if force_full {
            rows
        } else {
            extent.clamp(1, rows)
        }
    } else {
        super::chat::composer_rows(1, drawn, rows)
    }
}

impl ActiveBlock {
    /// `pub(super)`: only `TermView::new` constructs the live block, and it is
    /// the owner of the engine-side `raw_output` ring passed in here.
    pub(super) fn new(
        config: &Config,
        raw_output: Rc<RefCell<VecDeque<u8>>>,
        #[cfg(anvil_shared_terminal)] shared_active: Option<
            Rc<super::shared_active::SharedActiveTerminal>,
        >,
    ) -> Self {
        let widget = gtk::Box::new(Orientation::Vertical, 0);
        widget.add_css_class("block-active");
        if config.block_compact {
            widget.add_css_class("block-compact");
        }
        // focusable(false) keeps the holder Box from being a focus target, but we
        // must NOT set can_focus(false): in GTK4 that blocks all descendants
        // (including active_vte) from ever receiving focus.
        widget.set_focusable(false);
        widget.set_hexpand(true);
        // NOT vexpand: the input cell hugs its content (warp model). Its exact
        // height is driven by `update_input_height` in block_view/mod.rs via
        // height_request. With vexpand the cell would fill the whole viewport
        // regardless of the requested height.
        widget.set_vexpand(false);

        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let create_legacy = || {
            let terminal = create_active_terminal(config);
            terminal.set_hexpand(true);
            terminal.set_vexpand(false);
            terminal
        };
        #[cfg(not(any(anvil_vte_oracle, anvil_legacy_renderer)))]
        let surface = ActiveSurface::Shared(shared_active.expect("shared active terminal"));
        #[cfg(all(anvil_shared_terminal, any(anvil_vte_oracle, anvil_legacy_renderer)))]
        let surface = match shared_active {
            Some(terminal) => ActiveSurface::Shared(terminal),
            None => ActiveSurface::Legacy(create_legacy()),
        };
        #[cfg(not(anvil_shared_terminal))]
        let surface = ActiveSurface::Legacy(create_legacy());
        let vte_overlay = gtk::Overlay::new();
        vte_overlay.set_hexpand(true);
        vte_overlay.set_vexpand(false);
        match &surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => vte_overlay.set_child(Some(&terminal.widget)),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => vte_overlay.set_child(Some(terminal)),
        }

        let live_organism_surface = gtk::Fixed::new();
        live_organism_surface.set_hexpand(true);
        live_organism_surface.set_vexpand(true);
        live_organism_surface.set_halign(gtk::Align::Fill);
        live_organism_surface.set_valign(gtk::Align::Fill);
        live_organism_surface.set_overflow(gtk::Overflow::Hidden);
        live_organism_surface.set_can_target(false);
        live_organism_surface.set_focusable(false);
        live_organism_surface.set_visible(false);

        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        let unified_image_surface = {
            let unified_image_surface = gtk::Fixed::new();
            unified_image_surface.set_hexpand(true);
            unified_image_surface.set_vexpand(true);
            unified_image_surface.set_halign(gtk::Align::Fill);
            unified_image_surface.set_valign(gtk::Align::Fill);
            unified_image_surface.set_overflow(gtk::Overflow::Hidden);
            unified_image_surface.set_can_target(false);
            unified_image_surface.set_focusable(false);
            unified_image_surface.set_visible(false);
            // Paint above terminal cells but below the organism and chrome. The
            // insertion order is load-bearing: Unified's organism has no other
            // body surface and must never be silently covered by a large image.
            vte_overlay.add_overlay(&unified_image_surface);
            vte_overlay.set_measure_overlay(&unified_image_surface, false);
            vte_overlay.set_clip_overlay(&unified_image_surface, true);
            unified_image_surface
        };

        vte_overlay.add_overlay(&live_organism_surface);
        vte_overlay.set_measure_overlay(&live_organism_surface, false);
        vte_overlay.set_clip_overlay(&live_organism_surface, true);

        let unified_chrome_surface = {
            let unified_chrome_surface = gtk::DrawingArea::new();
            unified_chrome_surface.set_hexpand(true);
            unified_chrome_surface.set_vexpand(true);
            unified_chrome_surface.set_halign(gtk::Align::Fill);
            unified_chrome_surface.set_valign(gtk::Align::Fill);
            unified_chrome_surface.set_can_target(false);
            unified_chrome_surface.set_focusable(false);
            unified_chrome_surface.set_visible(false);
            vte_overlay.add_overlay(&unified_chrome_surface);
            vte_overlay.set_measure_overlay(&unified_chrome_surface, false);
            vte_overlay.set_clip_overlay(&unified_chrome_surface, true);
            unified_chrome_surface
        };

        let adjustment = match &surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => Some(terminal.scrollback().clone()),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.vadjustment(),
        };
        let live_scrollbar = gtk::Scrollbar::new(Orientation::Vertical, adjustment.as_ref());
        live_scrollbar.add_css_class("block-output-scrollbar");
        live_scrollbar.set_tooltip_text(Some(if config.terminal_mode.is_unified() {
            "Scroll terminal history"
        } else {
            "Scroll within the running output"
        }));
        live_scrollbar.set_halign(gtk::Align::End);
        live_scrollbar.set_visible(false);
        // Added last so it paints above the pass-through organism surface.

        // ── Live card clip ────────────────────────────────────────────────
        // The card is only as tall as the running command's output so far, but
        // the terminal underneath keeps the FULL viewport grid: that is the
        // winsize the child was told about (`pty_grid_size`), and anything that
        // addresses rows absolutely — `top`, `watch`, any repaint that clears
        // the screen without switching to the alternate one — would otherwise
        // be drawing into a grid too short to hold it.
        //
        // GTK derives the grid from the VTE's *allocation*: `set_size` cannot
        // hold a taller grid than the space the parent hands out (measured — an
        // explicit `set_size(200, 50)` reverted on the next reallocation), and
        // neither a ScrolledWindow/Viewport nor a plain non-FILL overlay child
        // keeps them apart (both squeeze the terminal to the visible height).
        // `gtk::Fixed` does: it allocates each child the size the child asked
        // for, whatever height the Fixed itself has. Riding it as a non-measured
        // overlay above a spacer means the card measures the spacer alone while
        // the terminal keeps every row, and `Overflow::Hidden` clips the rows
        // below the card — for input as well as for paint. Both dimensions of
        // the child's size request are required: inside a Fixed a `-1` collapses
        // the child to its minimum (the same recipe the organism surface uses).
        let live_spacer = gtk::Box::new(Orientation::Vertical, 0);
        live_spacer.set_hexpand(true);
        live_spacer.set_vexpand(false);
        let live_surface = super::resize_presentation::ResizeSurface::new();
        live_surface.set_overflow(gtk::Overflow::Hidden);
        live_surface.set_halign(gtk::Align::Fill);
        live_surface.set_valign(gtk::Align::Fill);
        live_surface.put(&vte_overlay, 0.0, 0.0);
        let live_clip = gtk::Overlay::new();
        live_clip.set_hexpand(true);
        live_clip.set_vexpand(false);
        live_clip.set_overflow(gtk::Overflow::Hidden);
        live_clip.set_child(Some(&live_spacer));
        live_clip.add_overlay(&live_surface);
        live_clip.set_measure_overlay(&live_surface, false);
        live_clip.set_clip_overlay(&live_surface, true);
        // The scrollbar rides the CLIP, not the terminal: `vte_overlay` is now
        // allocated the whole grid, so a scrollbar inside it would be sized
        // against rows the card is not showing and cut off halfway.
        live_clip.add_overlay(&live_scrollbar);
        widget.append(&live_clip);
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            let terminal = match &surface {
                ActiveSurface::Legacy(terminal) => Some(terminal),
                #[cfg(anvil_shared_terminal)]
                ActiveSurface::Shared(_) => None,
            };
            if let Some((terminal, adjustment)) =
                terminal.and_then(|terminal| terminal.vadjustment().map(|adj| (terminal, adj)))
            {
                let scrollbar = live_scrollbar.downgrade();
                let terminal = terminal.downgrade();
                let clip = live_clip.downgrade();
                let sync = move |adjustment: &gtk::Adjustment| {
                    let (Some(scrollbar), Some(terminal), Some(clip)) =
                        (scrollbar.upgrade(), terminal.upgrade(), clip.upgrade())
                    else {
                        return;
                    };
                    if scrollbar.adjustment() == *adjustment {
                        sync_live_scrollbar_width(
                            &scrollbar,
                            clip.width(),
                            terminal.measure(Orientation::Horizontal, -1).0,
                        );
                    }
                };
                sync(&adjustment);
                adjustment.connect_changed(sync);
            }
        }

        #[cfg(anvil_shared_terminal)]
        let shared_terminal = match &surface {
            ActiveSurface::Shared(terminal) => Some(terminal),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(_) => None,
        };
        #[cfg(anvil_shared_terminal)]
        if let Some(terminal) = shared_terminal {
            let adjustment = terminal.scrollback();
            live_scrollbar.set_adjustment(Some(adjustment));
            let scrollbar = live_scrollbar.downgrade();
            let terminal = Rc::downgrade(terminal);
            let clip = live_clip.downgrade();
            let sync = move |_adjustment: &gtk::Adjustment| {
                if let (Some(scrollbar), Some(terminal), Some(clip)) =
                    (scrollbar.upgrade(), terminal.upgrade(), clip.upgrade())
                {
                    let (left, _, cell_width, _) = terminal.cell_metrics();
                    sync_live_scrollbar_width(&scrollbar, clip.width(), left * 2 + cell_width);
                }
            };
            sync(adjustment);
            adjustment.connect_changed(sync);
        }
        ActiveBlock {
            widget,
            surface,
            vte_overlay,
            live_spacer,
            live_clip,
            resize_surface: live_surface,
            live_geometry: Cell::new((0, 0, 0)),
            live_extent_rows: Rc::new(Cell::new(0)),
            live_cursor_origin: Rc::new(Cell::new(None)),
            live_cursor_high: Rc::new(Cell::new(0)),
            preserve_live_scrollback: Cell::new(config.preserve_live_scrollback),
            live_organism_surface,
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            unified_image_surface,
            unified_chrome_surface,
            live_scrollbar,
            live_organism_visible: Cell::new(false),
            live_organism_alt_screen: Cell::new(false),
            raw_output,
        }
    }

    #[cfg(all(test, anvil_vte_oracle))]
    pub(super) fn new_legacy(config: &Config, raw_output: Rc<RefCell<VecDeque<u8>>>) -> Self {
        Self::new(
            config,
            raw_output,
            #[cfg(anvil_shared_terminal)]
            None,
        )
    }

    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(super) fn legacy_surface(&self) -> &Terminal {
        self.legacy_terminal().expect("legacy live terminal")
    }

    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(super) fn legacy_terminal(&self) -> Option<&Terminal> {
        match &self.surface {
            ActiveSurface::Legacy(terminal) => Some(terminal),
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(_) => None,
        }
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn shared_terminal(
        &self,
    ) -> Option<&Rc<super::shared_active::SharedActiveTerminal>> {
        match &self.surface {
            ActiveSurface::Shared(terminal) => Some(terminal),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(_) => None,
        }
    }

    pub(super) fn focus_widget(&self) -> gtk::Widget {
        match &self.surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => terminal.screen().clone().upcast(),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.clone().upcast(),
        }
    }

    pub(super) fn surface_adjustment(&self) -> Option<gtk::Adjustment> {
        match &self.surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => Some(terminal.scrollback().clone()),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.vadjustment(),
        }
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn shared_scrollbar_width(&self) -> i32 {
        self.live_scrollbar.measure(Orientation::Horizontal, -1).1
    }

    #[cfg(anvil_shared_terminal)]
    fn shared_live_width(&self, budget: i32, minimum: i32) -> (i32, i32) {
        let available = if self.live_clip.width() > 0 {
            budget.min(self.live_clip.width())
        } else {
            budget
        };
        live_width_budget(available, minimum, self.shared_scrollbar_width())
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn shared_composer_width_inset(&self) -> i32 {
        self.live_clip.margin_start()
            + self.live_clip.margin_end()
            + super::chat::COMPOSER_HORIZONTAL_CHROME
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn shared_unified_grid(
        &self,
        terminal: &super::shared_active::SharedActiveTerminal,
        viewport_width: i32,
        viewport_height: i32,
    ) -> Option<(i32, (u16, u16))> {
        if !self.widget.is_mapped() || viewport_height <= 1 {
            return None;
        }
        // Keep the same grid when the first archived row makes the scrollbar
        // interactive. Its reserved width does not depend on scroll position.
        let (left, _, cell_width, _) = terminal.cell_metrics();
        let (width, _) = self.shared_live_width(
            self.widget.width().min(viewport_width),
            left * 2 + cell_width,
        );
        if width <= 1 {
            return None;
        }
        Some((width, terminal.fit_grid(width, viewport_height)))
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn layout_shared_unified(
        &self,
        terminal: &super::shared_active::SharedActiveTerminal,
        viewport_width: i32,
        viewport_height: i32,
    ) -> Option<(u16, u16)> {
        let (width, grid) = self.shared_unified_grid(terminal, viewport_width, viewport_height)?;
        let (left, top, cell_width, cell_height) = terminal.cell_metrics();
        let (_, gutter) = self.shared_live_width(
            self.widget.width().min(viewport_width),
            left * 2 + cell_width,
        );
        sync_live_scrollbar_width(&self.live_scrollbar, width + gutter, left * 2 + cell_width);
        self.resize_surface.set_margin_end(gutter);
        let height = live_rows_height_px(cell_height, i64::from(grid.1), top * 2);
        self.set_shared_geometry((width, height, height));
        Some(grid)
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn layout_shared(
        &self,
        terminal: &super::shared_active::SharedActiveTerminal,
        canvas_width: i32,
        canvas_height: i32,
        state: BlockState,
        force_full: bool,
    ) -> Option<(u16, u16)> {
        // The inset belongs to the composer. Keep its rail budget during
        // native takeover so moving the clip cannot reflow the live grid.
        let (left, top, cell_width, cell_height) = terminal.cell_metrics();
        let (width, gutter) = self.shared_live_width(
            canvas_width - self.shared_composer_width_inset(),
            left * 2 + cell_width,
        );
        sync_live_scrollbar_width(&self.live_scrollbar, width + gutter, left * 2 + cell_width);
        self.resize_surface.set_margin_end(gutter);
        if width <= 1 || canvas_height <= 1 {
            return None;
        }
        let (cols, rows) = terminal.fit_grid(width, canvas_height);
        let rows = i64::from(rows);
        let visible = shared_visible_rows(
            state,
            rows,
            self.preserve_live_scrollback(),
            force_full,
            &self.live_extent_rows,
            || terminal.drawn_rows(),
        );
        let mut grid_height = live_rows_height_px(cell_height, rows, top * 2);
        let mut visible_height = live_rows_height_px(cell_height, visible, top * 2);
        if matches!(
            state,
            BlockState::CollectingOutput | BlockState::PostCommand
        ) {
            // Fallback glyphs can make GTK paragraphs taller than PTY cells.
            // Grow the scrollable presentation while preserving the child grid.
            visible_height = visible_height.max(terminal.rendered_rows_height(visible));
            grid_height = grid_height
                .max(visible_height)
                .max(terminal.rendered_rows_height(rows));
        }
        self.set_shared_geometry((width, grid_height, visible_height));
        Some((cols, rows as u16))
    }

    #[cfg(anvil_shared_terminal)]
    fn set_shared_geometry(&self, geometry: (i32, i32, i32)) {
        if self.live_geometry.replace(geometry) != geometry {
            self.vte_overlay.set_size_request(geometry.0, geometry.1);
            self.live_spacer.set_height_request(geometry.2);
        }
    }

    /// Snapshot the engine-owned capture for live-find. The engine replays
    /// the same ring into the finished card at finalize.
    pub(crate) fn output_text(&self) -> String {
        super::live_output_text(&self.raw_output)
    }

    /// Return at most `max_bytes` from the live capture for bounded find.
    /// Lossy conversion remains safe when the byte ceiling splits UTF-8.
    pub(crate) fn output_text_prefix(&self, max_bytes: usize) -> (String, bool) {
        let mut raw = self.raw_output.borrow_mut();
        if raw.is_empty() {
            return (String::new(), false);
        }
        let bytes = raw.make_contiguous();
        let end = bytes.len().min(max_bytes);
        (
            String::from_utf8_lossy(&bytes[..end]).into_owned(),
            end < bytes.len(),
        )
    }

    /// The column count the live VTE is wrapping at — the single source of truth
    /// for pre-wrapping finished blocks so they align with what the user watched.
    pub(crate) fn grid_cols(&self) -> usize {
        match &self.surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => usize::from(terminal.grid_size().0).max(20),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => terminal.column_count().max(20) as usize,
        }
    }

    /// Give the live terminal a `grid_px`-tall grid and show `visible_px` of it.
    ///
    /// The two are equal everywhere except while a command is running, where the
    /// card grows with the output and the grid stays a full viewport (see the
    /// clip construction in [`ActiveBlock::new`]). Returns whether anything
    /// changed, so callers can skip follow-up work on a no-op layout pass.
    ///
    /// The width comes from the clip's own allocation — inside a `gtk::Fixed`
    /// the terminal is allocated exactly what it requests, so it cannot pick up
    /// the pane width by expanding. Before the first allocation there is no
    /// width to hand out and the request is left alone; the next layout pass
    /// (contents, adjustment or resize settle tick) applies it.
    #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
    pub(crate) fn set_live_geometry(&self, cell_h: i32, grid_rows: i64, visible_rows: i64) -> bool {
        let cell_h = cell_h.max(1);
        let grid_rows = grid_rows.max(1);
        let visible_rows = visible_rows.clamp(1, grid_rows);
        // The same clip can be docked, mounted in a running card, or own the
        // full native viewport. Its real allocation includes the current CSS
        // and split width; a canvas-minus-fixed-insets estimate cannot follow
        // those seats and leaves full-screen applications on a stale grid.
        let width_px = sync_live_scrollbar_width(
            &self.live_scrollbar,
            self.live_clip.width(),
            self.legacy_surface().measure(Orientation::Horizontal, -1).0,
        );
        self.resize_surface
            .set_margin_end((self.live_clip.width() - width_px).max(0));
        let insets = terminal_vertical_insets(self.legacy_surface());
        let visible_px = live_rows_height_px(cell_h, visible_rows, insets);
        if width_px <= 0 {
            // Before the first allocation there is no width to hand out, but
            // the card height does not depend on one and the caller has already
            // moved the holder's request: leave the two in step.
            self.live_spacer.set_height_request(visible_px);
            return false;
        }
        // Ask for a sliver more than the grid needs. The terminal takes its row
        // count from the allocation, and a container that hands back a pixel or
        // two less than requested would cost a whole row; anything under one
        // cell cannot add one.
        let grid_px = live_rows_height_px(cell_h, grid_rows, insets).saturating_add(cell_h - 1);
        let geometry = (width_px, grid_px, visible_px);
        if self.live_geometry.get() == geometry {
            return false;
        }
        self.live_geometry.set(geometry);
        self.vte_overlay.set_size_request(width_px, grid_px);
        self.live_spacer.set_height_request(visible_px);
        true
    }

    /// The measured live card. The pane resize watcher keys off its width:
    /// the terminal is sized by an explicit request now and cannot follow the
    /// pane on its own.
    pub(crate) fn live_clip(&self) -> gtk::Overlay {
        self.live_clip.clone()
    }

    /// Whether the live surface keeps the previous command's scrollback at the
    /// prompt. Read by `block_layout_active_surface`; written by
    /// `TermView::reload_config` so a runtime config change is not stale here.
    pub(crate) fn preserve_live_scrollback(&self) -> bool {
        self.preserve_live_scrollback.get()
    }

    pub(crate) fn set_preserve_live_scrollback(&self, preserve: bool) {
        self.preserve_live_scrollback.set(preserve);
    }

    /// Shared high-water extent, cloned into `block_layout_active_surface`.
    pub(crate) fn live_extent_rows(&self) -> Rc<Cell<i64>> {
        self.live_extent_rows.clone()
    }

    /// Shared measurement origin, cloned into `block_layout_active_surface`.
    pub(crate) fn live_cursor_origin(&self) -> Rc<Cell<Option<i64>>> {
        self.live_cursor_origin.clone()
    }

    pub(crate) fn live_cursor_high(&self) -> Rc<Cell<i64>> {
        self.live_cursor_high.clone()
    }

    /// Height of the live card in pixels — the part of the grid the user can
    /// see. Live widgets positioned over the terminal (the organism) must stay
    /// inside it or they are clipped away.
    pub(crate) fn live_visible_height_px(&self) -> i32 {
        let (_, _, visible) = self.live_geometry.get();
        if visible > 0 {
            visible
        } else {
            self.live_surface_size().1
        }
    }

    pub(super) fn live_surface_size(&self) -> (i32, i32) {
        match &self.surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => (
                terminal.widget.width().max(0),
                terminal.widget.height().max(0),
            ),
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => (terminal.width().max(0), terminal.height().max(0)),
        }
    }

    pub(super) fn live_cell_size(&self) -> (i32, i32) {
        match &self.surface {
            #[cfg(anvil_shared_terminal)]
            ActiveSurface::Shared(terminal) => {
                let (_, _, width, height) = terminal.cell_metrics();
                (width, height)
            }
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            ActiveSurface::Legacy(terminal) => {
                (terminal.char_width() as i32, terminal.char_height() as i32)
            }
        }
    }

    #[cfg(anvil_shared_terminal)]
    pub(super) fn shared_organism_rect_is_blank(
        &self,
        x: f64,
        y: f64,
        width: i32,
        height: i32,
    ) -> bool {
        self.shared_terminal().is_none_or(|terminal| {
            y + f64::from(height) <= f64::from(self.live_visible_height_px())
                && terminal.embedded().painted_primary_rect_is_blank(
                    &self.vte_overlay,
                    gtk::graphene::Rect::new(x as f32, y as f32, width as f32, height as f32),
                )
        })
    }

    /// Reset the live VTE for the next prompt (anvil block.rs:1028-1044). `reset`
    /// acts immediately, but already-queued feed() bytes are processed async, so the
    /// in-stream clear (fed after them) wipes stale output in the correct order.
    ///
    /// `preserve_scrollback`: when true, keep the VTE's buffer + scrollback intact
    /// (SGR state is soft-reset). This mirrors a traditional VTE where PageUp
    /// at a prompt reveals the previous command's output tail. The default (false)
    /// wipes the live VTE on every PromptStart, since the finished blocks above
    /// already hold the authoritative scrollback.
    ///
    /// Deliberately does NOT touch the `raw_output` ring: that is engine-owned
    /// state, cleared explicitly by the reader engine around this reset (see
    /// `RenderBackend::reset_active_surface`).
    pub(crate) fn reset_active(&self, preserve_scrollback: bool) {
        // A new command starts a new card: forget how far the last one grew,
        // and the row its predecessor grew from.
        self.live_extent_rows.set(0);
        // Forget where the last card began. The next one re-latches its origin
        // from the prompt's own cursor samples; nothing here can name a row in
        // that coordinate system yet, because the bytes below are applied
        // asynchronously.
        self.live_cursor_origin.set(None);
        self.live_cursor_high.set(0);
        #[cfg(anvil_shared_terminal)]
        if let Some(terminal) = self.shared_terminal() {
            terminal.output().reset_prompt(preserve_scrollback);
            #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
            return;
        }
        #[cfg(any(anvil_vte_oracle, anvil_legacy_renderer))]
        {
            let terminal = self.legacy_surface();
            if preserve_scrollback {
                terminal.feed(b"\x1b[0m");
                // Kept scrollback means no VTE reset, so a program that died
                // with mouse or focus reporting on would leave libvte turning the
                // shell's clicks into reports. Switch them off by hand, as the
                // reset below does for the default path.
                terminal.feed(super::MOUSE_AND_FOCUS_REPORTING_OFF);
            } else {
                terminal.reset(true, true);
                terminal.feed(b"\x1b[H\x1b[2J\x1b[3J");
            }
        }
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.widget
    }

    /// Switch the live input cell's density. Unified's holder carries
    /// `block-fullscreen` instead and is left alone by its caller.
    pub(crate) fn set_compact(&self, compact: bool) {
        if compact {
            self.widget.add_css_class("block-compact");
        } else {
            self.widget.remove_css_class("block-compact");
        }
    }

    pub(crate) fn grab_focus(&self) {
        self.focus_widget().grab_focus();
    }

    pub(crate) fn set_live_organism_visible(&self, visible: bool) {
        self.live_organism_visible.set(visible);
        self.sync_live_organism_visibility();
    }

    pub(crate) fn set_live_organism_alt_screen(&self, alt_screen: bool) {
        let (desired, alt_screen) =
            live_organism_alt_transition(self.live_organism_visible.get(), alt_screen);
        self.live_organism_visible.set(desired);
        self.live_organism_alt_screen.set(alt_screen);
        self.sync_live_organism_visibility();
    }

    pub(crate) fn live_organism_alt_screen(&self) -> bool {
        self.live_organism_alt_screen.get()
    }

    fn sync_live_organism_visibility(&self) {
        self.live_organism_surface
            .set_visible(live_organism_is_visible(
                self.live_organism_visible.get(),
                self.live_organism_alt_screen.get(),
            ));
    }
}

fn live_organism_alt_transition(desired: bool, entering: bool) -> (bool, bool) {
    if entering {
        // Exit only removes the override; a later measured heartbeat opts in
        // again instead of resurrecting stale pre-TUI coordinates.
        (false, true)
    } else {
        (desired, false)
    }
}

fn live_organism_is_visible(desired: bool, alt_screen: bool) -> bool {
    desired && !alt_screen
}

// ─── TermView state machine ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BlockState {
    /// Waiting for first PromptStart or any bytes
    Idle,
    /// Between PromptStart and PromptEnd — collecting prompt text
    CollectingPrompt,
    /// Between PromptEnd and CommandStart — user is typing
    AwaitingCommand,
    /// Between CommandStart and CommandEnd — collecting output
    CollectingOutput,
    /// Inside full-screen app (vim/less/etc.)
    AltScreen,
    /// Between CommandEnd and next PromptStart — still collecting late output
    PostCommand,
    /// Shell has no OSC-133 integration: route all bytes to the raw VTE so output
    /// is never dropped. Entered from Idle when output arrives but no FTCS event
    /// has been seen within the startup grace window. Recovered to block mode if a
    /// PromptStart ever arrives (late-loading integration).
    RawFallback,
}

/// Right capsules remain bounded even for multi-line commands. The original
/// text, source identity and read-only VTE are unchanged; only wrapping differs.
fn chat_command_columns(command: &str, pane_cols: i64) -> i64 {
    let longest = command
        .lines()
        .map(unicode_width::UnicodeWidthStr::width)
        .max()
        .unwrap_or(1) as i64;
    longest.max(12).min((pane_cols * 3 / 4).max(1))
}

#[cfg(test)]
mod chat_geometry_tests {
    use super::*;

    #[cfg(anvil_shared_terminal)]
    #[test]
    fn drawn_rows_are_lazy_only_when_the_grid_determines_height() {
        use BlockState::*;
        let high_water = Cell::new(2);
        for state in [
            Idle,
            RawFallback,
            AltScreen,
            CollectingPrompt,
            AwaitingCommand,
            CollectingOutput,
            PostCommand,
        ] {
            for preserve in [false, true] {
                if preserve || matches!(state, Idle | RawFallback | AltScreen) {
                    let height =
                        shared_visible_rows(state, 20, preserve, false, &high_water, || {
                            panic!("unnecessary frame capture for {state:?}")
                        });
                    assert_eq!(height, 20);
                    assert_eq!(high_water.get(), 2);
                }
            }
        }
        let height = |state, force, drawn| {
            shared_visible_rows(state, 20, false, force, &high_water, || drawn)
        };
        assert_eq!(
            height(CollectingPrompt, false, 4),
            super::super::chat::composer_rows(1, 4, 20)
        );
        assert_eq!(high_water.get(), 2);
        assert_eq!(height(CollectingOutput, true, 9), 20);
        assert_eq!(high_water.get(), 9);
        assert_eq!(height(PostCommand, false, 3), 9);
        assert_eq!(height(CollectingOutput, false, 22), 20);
        assert_eq!(high_water.get(), 22);
    }

    #[test]
    fn live_rail_leaves_one_cell_before_using_a_tiny_clip() {
        assert_eq!(live_width_budget(320, 12, 18), (302, 18));
        assert_eq!(live_width_budget(30, 12, 18), (12, 18));
        assert_eq!(live_width_budget(29, 12, 18), (29, 0));
        assert_eq!(live_width_budget(5, 12, 18), (5, 0));
        assert_eq!(live_width_budget(0, 12, 18), (0, 0));
    }

    #[cfg(anvil_shared_terminal)]
    #[test]
    #[ignore = "requires an isolated native GTK display"]
    fn live_rail_clears_shared_terminal_and_preserves_columns_across_overflow() {
        gtk::init().expect("GTK display");
        let settle = || {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(120);
            while std::time::Instant::now() < until {
                while glib::MainContext::default().iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        for mode in [
            crate::config::TerminalMode::Block,
            crate::config::TerminalMode::Chat,
            crate::config::TerminalMode::Unified,
        ] {
            let mut config = Config::safe_defaults();
            config.terminal_mode = mode;
            super::super::install_block_css(&config);
            let pty = Rc::new(crate::pty::OwnedPty::from_openpty(Some(true)).unwrap());
            let terminal =
                super::super::shared_active::SharedActiveTerminal::new(&config, pty.clone())
                    .expect("shared terminal");
            let active = ActiveBlock::new(
                &config,
                Rc::new(RefCell::new(std::collections::VecDeque::new())),
                Some(terminal.clone()),
            );
            // A realistic clip narrower than its canvas catches accidental
            // canvas-only sizing in both docked and running presentations.
            active.live_clip.set_margin_start(15);
            active.live_clip.set_margin_end(21);
            let window = gtk::Window::builder()
                .default_width(640)
                .default_height(480)
                .child(active.widget())
                .build();
            window.present();
            settle();
            for requested_width in [640, 360, 760] {
                window.set_default_size(requested_width, 480);
                settle();
                let mut columns = None;
                for overflow in [false, true, false] {
                    let rail = terminal.scrollback();
                    rail.configure(
                        0.0,
                        0.0,
                        if overflow { 100.0 } else { 24.0 },
                        1.0,
                        24.0,
                        24.0,
                    );
                    let grid = if mode.is_unified() {
                        active.layout_shared_unified(&terminal, window.width(), 400)
                    } else {
                        active.layout_shared(
                            &terminal,
                            window.width(),
                            400,
                            BlockState::RawFallback,
                            false,
                        )
                    }
                    .unwrap();
                    terminal.resize(grid.0, grid.1).unwrap();
                    let output = format!(
                        "\x1b[2J\x1b[Hremote prompt> {}",
                        ".".repeat(usize::from(grid.0).saturating_sub(15)),
                    );
                    terminal.feed(output.as_bytes());
                    settle();
                    assert_eq!(terminal.grid_size(), grid);
                    assert_eq!(pty.test_slave_winsize(), grid);
                    let viewport = terminal
                        .screen()
                        .ancestor(gtk::ScrolledWindow::static_type())
                        .and_downcast::<gtk::ScrolledWindow>()
                        .expect("shared terminal viewport");
                    let horizontal = viewport.hadjustment();
                    assert!(
                        horizontal.upper() <= horizontal.page_size(),
                        "the full input row and caret must fit at {requested_width}px in {mode:?}: {} > {}",
                        horizontal.upper(), horizontal.page_size(),
                    );
                    let bar = &active.live_scrollbar;
                    let clip = active.live_clip();
                    let bounds = active.vte_overlay.compute_bounds(&clip).unwrap();
                    let bar_bounds = bar.compute_bounds(&clip).unwrap();
                    assert!(bounds.x() + bounds.width() <= bar_bounds.x() + 0.01);
                    let surface = active.resize_surface.compute_bounds(&clip).unwrap();
                    assert!(surface.x() + surface.width() <= bar_bounds.x() + 0.01);
                    assert!(bar.is_visible() && bar.is_mapped());
                    assert_eq!(*columns.get_or_insert(grid.0), grid.0);
                    // Geometry fitting may refresh the native adjustment. Set
                    // its overflow again to exercise the production callback.
                    rail.configure(
                        0.0,
                        0.0,
                        if overflow { 100.0 } else { 24.0 },
                        1.0,
                        24.0,
                        24.0,
                    );
                    assert_eq!(bar.opacity(), if overflow { 1.0 } else { 0.0 });
                    assert_eq!(bar.can_target(), overflow);
                    assert_eq!(bar.can_focus(), overflow);
                }
            }
            if !mode.is_unified() {
                // Reflowing a short command must not push the previous card
                // off screen by reserving the entire PTY grid for its output.
                terminal.feed(b"\x1b[2J\x1b[Hone\r\ntwo\r\nthree");
                settle();
                for width in [640, 760] {
                    window.set_default_size(width, 480);
                    settle();
                    for state in [BlockState::CollectingOutput, BlockState::PostCommand] {
                        let grid = active
                            .layout_shared(&terminal, window.width(), 400, state, false)
                            .unwrap();
                        terminal.resize(grid.0, grid.1).unwrap();
                        settle();
                        let (_, top, _, cell_height) = terminal.cell_metrics();
                        let visible = active.live_visible_height_px();
                        assert!(visible >= live_rows_height_px(cell_height, 3, top * 2));
                        assert!(
                            visible < live_rows_height_px(cell_height, i64::from(grid.1), top * 2)
                        );
                        assert_eq!(pty.test_slave_winsize(), grid);
                    }
                }
                terminal.update_theme(&config, 1.45);
                let layout = |state| {
                    active
                        .layout_shared(&terminal, window.width(), 400, state, true)
                        .unwrap()
                };
                let grid = layout(BlockState::CollectingOutput);
                terminal.resize(grid.0, grid.1).unwrap();
                let output = format!(
                    "\x1b[2J\x1b[H{}\x1b[7mstatus at the bottom\x1b[0m",
                    "\x1b[1m作业进度 🧑‍💻\x1b[0m | update\r\n".repeat(usize::from(grid.1 - 1)),
                );
                terminal.feed(output.as_bytes());
                settle();
                for state in [BlockState::CollectingOutput, BlockState::PostCommand] {
                    assert_eq!(layout(state), grid);
                    settle();
                    assert_eq!(terminal.grid_size(), grid);
                    assert_eq!(pty.test_slave_winsize(), grid);
                    let screen = terminal.screen();
                    let last = screen
                        .buffer()
                        .iter_at_line(i32::from(grid.1 - 1))
                        .expect("the final status line was rendered");
                    let (y, height) = screen.line_yrange(&last);
                    let (_, bottom) =
                        screen.buffer_to_window_coords(gtk::TextWindowType::Widget, 0, y + height);
                    let clip = active.live_clip();
                    let bottom = screen
                        .compute_point(&clip, &gtk::graphene::Point::new(0.0, bottom as f32))
                        .unwrap();
                    assert!(
                        bottom.y() <= clip.height() as f32,
                        "the final {mode:?} status row ends at {}, beyond the {}px clip",
                        bottom.y(),
                        clip.height(),
                    );
                }
            }
            window.close();
        }
    }
    #[test]
    fn capsule_width_is_bounded_for_short_wide_and_multiline_commands() {
        assert_eq!(super::chat_command_columns("pwd", 80), 12);
        assert_eq!(super::chat_command_columns(&"x".repeat(200), 80), 60);
        assert_eq!(super::chat_command_columns("pwd\nprintf '界界界'", 80), 15);
        assert_eq!(super::chat_command_columns("pwd", 8), 6);
    }
}

#[cfg(test)]
#[path = "fold_preview_tests.rs"]
mod fold_preview_tests;

#[cfg(test)]
mod command_reuse_labels_tests {
    use super::*;

    #[test]
    #[ignore = "requires DISPLAY; run explicitly under Xvfb"]
    fn recall_header_describes_insert_only_action() {
        gtk::init().expect("GTK display");
        let config = Config::safe_defaults();
        let card = FinishedBlock::new(
            1,
            "$ ",
            "printf hello",
            None,
            "hello",
            Some(0),
            &config,
            None,
            None,
            None,
            80,
        );
        assert_eq!(
            card.rerun_btn.tooltip_text().as_deref(),
            Some("Recall command · fill prompt without running")
        );
    }
}
