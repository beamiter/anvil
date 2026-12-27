//! export — extracted from block_view (mechanical split, no logic changes)
//!
//! Serializes completed backend records to JSON / Markdown for the user-facing
//! export actions, plus a clipboard-copy helper for Block's right-click menu.
//! Block records include snapshotted output; a Unified record exports the
//! bounded snapshot retained beside it, and `output_available: false` with no
//! `output` key when none is retained.

use super::export_policy::{redact, DirectoryConditions, MAX_EXPORT_RECORDS, WARNING};
pub(crate) use super::export_policy::{ExportPrivacy, ExportSelection};
use super::session_export_io::{self, Cancellation};
use gtk::prelude::*;
use relm4::gtk;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use super::{
    markdown_fence, strip_ansi, BackendRecordRef, BackendRecords, CompletedCommandRecord, TermView,
    ZoneOutputSnapshot, MAX_ZONE_SNAPSHOT_BYTES,
};

#[derive(serde::Serialize)]
struct MetadataRecordExport<'a> {
    id: u64,
    cmd: &'a str,
    exit_code: Option<i32>,
    start_time_ms: Option<u64>,
    end_time_ms: Option<u64>,
    duration_ms: Option<u64>,
    cwd: Option<&'a str>,
    is_background: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    completion_provenance: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lifecycle_health: Option<&'a str>,
    /// The bounded finalize-time snapshot. Omitted — never an empty string —
    /// when no snapshot is retained (none was captured, or the global budget
    /// evicted it).
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<&'a str>,
    /// `Some` exactly when `output` is; `true` when the snapshot holds only
    /// part of the command's output.
    #[serde(skip_serializing_if = "Option::is_none")]
    output_truncated: Option<bool>,
    output_available: bool,
}

fn metadata_record_export<'a>(
    record: &'a CompletedCommandRecord,
    snapshot: Option<&'a ZoneOutputSnapshot>,
) -> MetadataRecordExport<'a> {
    MetadataRecordExport {
        id: record.id,
        cmd: &record.cmd,
        exit_code: record.exit_code,
        start_time_ms: record
            .timing_is_authoritative()
            .then_some(record.start_time_ms)
            .flatten(),
        end_time_ms: record
            .timing_is_authoritative()
            .then_some(record.end_time_ms)
            .flatten(),
        duration_ms: record
            .timing_is_authoritative()
            .then_some(record.duration_ms)
            .flatten(),
        cwd: record.cwd.as_deref(),
        is_background: record.is_background,
        completion_provenance: (!record.is_background)
            .then_some(record.completion_provenance.schema_name()),
        lifecycle_health: (!record.is_background)
            .then_some(record.lifecycle_health().schema_name()),
        output: snapshot.map(|snapshot| snapshot.plain.as_str()),
        output_truncated: snapshot.map(|snapshot| snapshot.truncated),
        output_available: snapshot.is_some(),
    }
}

fn metadata_record_markdown(
    record: &CompletedCommandRecord,
    snapshot: Option<&ZoneOutputSnapshot>,
) -> String {
    let mut markdown = if record.is_background {
        "## Background Output\n\n".to_string()
    } else {
        let fence = markdown_fence(&record.cmd);
        format!(
            "## Command Record\n\n**Command:**\n{fence}bash\n{}\n{fence}\n\n",
            record.cmd
        )
    };
    match snapshot {
        Some(snapshot) => {
            markdown.push_str("**Output:**");
            if snapshot.truncated {
                markdown.push_str(&format!(
                    " (truncated to the last {} KiB)",
                    MAX_ZONE_SNAPSHOT_BYTES / 1024
                ));
            }
            let fence = markdown_fence(&snapshot.plain);
            markdown.push_str(&format!("\n{fence}\n{}\n{fence}\n\n", snapshot.plain));
        }
        None => markdown.push_str(
            "**Output:** unavailable (retained on the live Unified terminal surface only)\n\n",
        ),
    }
    if !record.is_background {
        match record.exit_code {
            Some(code) => markdown.push_str(&format!("**Exit Code:** {code}\n\n")),
            None => markdown.push_str("**Exit Code:** unknown (the shell reported none)\n\n"),
        }
        markdown.push_str(&format!(
            "**Lifecycle:** {} ({})\n\n",
            record.lifecycle_health().schema_name(),
            record.completion_provenance.schema_name(),
        ));
    }
    if let Some(duration_ms) = record
        .timing_is_authoritative()
        .then_some(record.duration_ms)
        .flatten()
    {
        markdown.push_str(&format!(
            "**Duration:** {:.3}s\n\n",
            duration_ms as f64 / 1_000.0
        ));
    }
    // Same reproduction context Block's own card export carries.
    if let Some(cwd) = record.cwd.as_deref().filter(|cwd| !cwd.is_empty()) {
        // OSC-provided paths can contain Markdown links, images, HTML, or
        // backticks. Keep the original bytes inert inside their own fence.
        let fence = markdown_fence(cwd);
        markdown.push_str(&format!("**Directory:**\n{fence}\n{cwd}\n{fence}\n\n"));
    }
    markdown
}

fn record_json(record: BackendRecordRef<'_>) -> String {
    match record {
        BackendRecordRef::Block(record) => record.to_json(),
        BackendRecordRef::Metadata { record, snapshot } => {
            serde_json::to_string_pretty(&metadata_record_export(record, snapshot))
                .unwrap_or_else(|_| "{}".to_string())
        }
    }
}

fn record_markdown(record: BackendRecordRef<'_>) -> String {
    match record {
        BackendRecordRef::Block(record) => record.to_markdown(),
        BackendRecordRef::Metadata { record, snapshot } => {
            metadata_record_markdown(record, snapshot)
        }
    }
}

fn records_json(records: &BackendRecords<'_>) -> String {
    match records {
        BackendRecords::Blocks(records) => {
            serde_json::to_string_pretty(&**records).unwrap_or_else(|_| "[]".to_string())
        }
        BackendRecords::Metadata(store) => {
            let exports: Vec<_> = store
                .records
                .iter()
                .map(|record| metadata_record_export(record, store.snapshot(record.id)))
                .collect();
            serde_json::to_string_pretty(&exports).unwrap_or_else(|_| "[]".to_string())
        }
    }
}

/// On-disk formats for whole-session export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionExportFormat {
    Markdown,
    Json,
}

impl SessionExportFormat {
    fn extension(self) -> &'static str {
        match self {
            SessionExportFormat::Markdown => "md",
            SessionExportFormat::Json => "json",
        }
    }
}

/// `session-<stamp>.<ext>` with a numeric suffix for same-second collisions.
#[cfg(test)]
fn export_file_name(stamp: &str, extension: &str, attempt: u32) -> String {
    if attempt == 0 {
        format!("session-{stamp}.{extension}")
    } else {
        format!("session-{stamp}-{attempt}.{extension}")
    }
}

#[cfg(test)]
type TestSync = Box<dyn FnOnce(&std::fs::File) -> io::Result<()> + Send>;
#[cfg(test)]
thread_local! {
    static TEST_SYNC: std::cell::RefCell<Option<TestSync>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn set_test_sync(hook: impl FnOnce(&std::fs::File) -> io::Result<()> + Send + 'static) {
    TEST_SYNC.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

// Bound GTK selection scanning even when a retained history exceeds the copy budget.
const MAX_EXPORT_SCAN_RECORDS: usize = 65_536;
const MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;
const DIRECTORY_SCAN_ERROR: &str =
    "Working directory scan exceeds 16 MiB. Choose a different export range.";

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExportContent {
    Full,
    CommandSummary,
}

impl ExportContent {
    fn is_full(&self) -> bool {
        *self == Self::Full
    }
}

// A separate allowlist keeps prompts, output buffers, markup and working
// directories out of the snapshot, even when Original is selected.
#[derive(serde::Serialize)]
struct CommandSummary {
    id: u64,
    cmd: String,
    exit_code: Option<i32>,
    is_background: bool,
    command_exact: bool,
    command_truncated: bool,
}

impl CommandSummary {
    fn capture(record: BackendRecordRef<'_>) -> Self {
        use super::CommandTextSource;
        let (exact, truncated) = match record {
            BackendRecordRef::Block(r) => (r.command_exact, r.command_truncated),
            BackendRecordRef::Metadata { record, .. } => (
                record.command_source == CommandTextSource::ShellReported,
                record.command_source == CommandTextSource::ScreenAfterTruncation,
            ),
        };
        let is_background = record.is_background();
        Self {
            id: record.id(),
            cmd: record.command().to_owned(),
            exit_code: record.exit_code(),
            is_background,
            command_exact: !is_background && exact && !truncated,
            command_truncated: !is_background && truncated,
        }
    }

    fn markdown(&self) -> String {
        if self.is_background {
            return format!("Record #{} · Background activity (no command)\n", self.id);
        }
        let provenance = if self.command_truncated {
            "Command text truncated"
        } else if self.command_exact {
            "Shell-reported command"
        } else {
            "Command text may be approximate or redacted"
        };
        let status = self
            .exit_code
            .map_or_else(|| "unknown".to_owned(), |code| code.to_string());
        let fence = markdown_fence(&self.cmd);
        format!(
            "Record #{} · {provenance}\n\n{fence}\n{}\n{fence}\n\n**Exit Code:** {status}\n",
            self.id, self.cmd
        )
    }
}

enum OwnedRecord {
    Block(super::BlockData),
    Metadata(CompletedCommandRecord, Option<ZoneOutputSnapshot>),
    Summary(CommandSummary),
}
impl OwnedRecord {
    fn markdown(&self) -> String {
        match self {
            Self::Block(record) => record.to_markdown(),
            Self::Metadata(record, snapshot) => metadata_record_markdown(record, snapshot.as_ref()),
            Self::Summary(record) => record.markdown(),
        }
    }
}
impl serde::Serialize for OwnedRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Block(record) => record.serialize(serializer),
            Self::Summary(record) => record.serialize(serializer),
            Self::Metadata(record, snapshot) => {
                metadata_record_export(record, snapshot.as_ref()).serialize(serializer)
            }
        }
    }
}

// Summary records already carry every selected ID. Repeating a few thousand
// IDs in the preamble can exhaust the preview before the first command.
#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SelectionMetadata {
    Ids {
        count: usize,
    },
    TimeRange,
    CommandDuration,
    ExitCodesAndDuration,
    WorkingDirectory {
        #[serde(flatten)]
        conditions: Option<DirectoryConditions>,
    },
    #[serde(untagged)]
    Range(ExportSelection),
}

#[derive(serde::Serialize)]
struct ExportMetadata {
    schema_version: u32,
    #[serde(skip_serializing_if = "ExportContent::is_full")]
    content: ExportContent,
    included_fields: &'static str,
    selection: SelectionMetadata,
    privacy: ExportPrivacy,
    omitted_records: usize,
    redacted_lines: usize,
    redacted_directory_fields: usize,
    truncated_command_records: usize,
    truncated_output_records: usize,
    unavailable_output_records: usize,
    warning: &'static str,
}
impl ExportMetadata {
    fn redact_directory(&mut self, cwd: &mut Option<String>) {
        if let Some(cwd) = cwd {
            *cwd = if cwd.len() < "[REDACTED DIRECTORY]".len() {
                "*".repeat(cwd.len())
            } else {
                "[REDACTED DIRECTORY]".into()
            };
            self.redacted_directory_fields += 1;
        }
    }
}

pub(crate) struct SessionExportSnapshot(Vec<OwnedRecord>, Option<ExportMetadata>);
pub(crate) struct PreparedExport {
    pub(crate) snapshot: SessionExportSnapshot,
    preview: String,
    truncated: bool,
}

impl PreparedExport {
    /// GTK text cannot contain an embedded NUL. Keep the saved document
    /// intact and make this substitution explicit in the review window.
    pub(crate) fn display_text(&self) -> std::borrow::Cow<'_, str> {
        if self.preview.contains('\0') {
            self.preview.replace('\0', "␀").into()
        } else {
            self.preview.as_str().into()
        }
    }

    /// One-click sharing only exposes a complete, redacted document. Use
    /// the worker's immutable bytes, never the live controls or text buffer.
    pub(crate) fn clipboard_text(&self) -> Result<&str, &'static str> {
        if self.preview.contains('\0') {
            return Err("NUL bytes appear as ␀ in the preview. Copy is unavailable.");
        }
        if self.truncated {
            return Err("Preview exceeds 64 KiB. Choose a smaller range to copy.");
        }
        if self
            .snapshot
            .1
            .as_ref()
            .is_none_or(|m| m.privacy != ExportPrivacy::Redacted)
        {
            return Err("Copy requires a redacted export.");
        }
        Ok(&self.preview)
    }
}

const PREVIEW_LIMIT: usize = 64 * 1024;

struct PreviewWriter {
    bytes: Vec<u8>,
    truncated: bool,
}
impl Write for PreviewWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let keep = bytes
            .len()
            .min(PREVIEW_LIMIT.saturating_sub(self.bytes.len()));
        self.bytes.extend_from_slice(&bytes[..keep]);
        self.truncated |= keep < bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl SessionExportSnapshot {
    pub(crate) fn record_count(&self) -> usize {
        self.0.len()
    }

    fn capture(records: &BackendRecords<'_>) -> io::Result<Self> {
        Self::capture_selected(records, &ExportSelection::All, None)
    }
    fn capture_selected(
        records: &BackendRecords<'_>,
        selection: &ExportSelection,
        reviewed: Option<ExportContent>,
    ) -> io::Result<Self> {
        let summary = reviewed == Some(ExportContent::CommandSummary);
        let selected_ids = selection.validated_ids().map_err(io::Error::other)?;
        if !matches!(selection, ExportSelection::All) && records.len() > MAX_EXPORT_SCAN_RECORDS {
            return Err(io::Error::other("history exceeds the 65536-record selection scan budget; export an individual block instead"));
        }
        let too_large = || {
            io::Error::other("session exceeds export snapshot budget (4096 records / 16 MiB); export individual blocks instead")
        };
        // Classify each retained record once, then size and clone only the
        // bounded selection. Preserve backend order, including repeated failures.
        let mut selected = Vec::new();
        let mut directory_budget = MAX_EXPORT_BYTES;
        for record in records.iter() {
            let include = match selection {
                ExportSelection::All => true,
                ExportSelection::Failed => {
                    super::block_is_failure(record.command(), record.exit_code())
                }
                // The backend strips raw status from background records. An
                // unknown status is never success, even on legacy records.
                ExportSelection::ExitCode { code } => record.exit_code() == Some(*code),
                ExportSelection::ExitCodes { codes } => {
                    record.exit_code().is_some_and(|code| codes.contains(code))
                }
                ExportSelection::CommandDuration { duration } => {
                    record.duration_ms().is_some_and(|ms| duration.contains(ms))
                }
                ExportSelection::ExitCodesAndDuration { codes, duration } => {
                    record.exit_code().is_some_and(|code| codes.contains(code))
                        && record.duration_ms().is_some_and(|ms| duration.contains(ms))
                }
                ExportSelection::WorkingDirectory { folder, conditions } => {
                    if record.is_background() {
                        continue;
                    }
                    // Bound foreground directory bytes separately from the
                    // snapshot, including misses and summary-only exports.
                    let cwd = record.cwd();
                    directory_budget = directory_budget
                        .checked_sub(cwd.map_or(0, str::len))
                        .ok_or_else(|| io::Error::other(DIRECTORY_SCAN_ERROR))?;
                    conditions.codes.is_none_or(|codes| {
                        record.exit_code().is_some_and(|code| codes.contains(code))
                    }) && conditions.duration.is_none_or(|duration| {
                        record.duration_ms().is_some_and(|ms| duration.contains(ms))
                    }) && folder.matches(cwd)
                }
                ExportSelection::Ids { .. }
                | ExportSelection::Bookmarked { .. }
                | ExportSelection::SearchResults { .. } => selected_ids.contains(&record.id()),
                ExportSelection::TimeRange { start_ms, end_ms } => {
                    let start = match record {
                        BackendRecordRef::Block(r) => {
                            r.timing_is_authoritative().then_some(r.start_time_ms)
                        }
                        BackendRecordRef::Metadata { record: r, .. } => {
                            r.timing_is_authoritative().then_some(r.start_time_ms)
                        }
                    };
                    super::export_policy::in_time_range(*start_ms, *end_ms, start.flatten())
                }
            };
            if include {
                if selected.len() == MAX_EXPORT_RECORDS {
                    return Err(too_large());
                }
                selected.push(record);
            }
        }
        if selected.is_empty() {
            match selection {
                ExportSelection::Failed => {
                    return Err(io::Error::other(
                        "No failed commands in the retained session. Choose another range.",
                    ))
                }
                ExportSelection::ExitCode { code } => {
                    let message = format!("No retained commands reported exit code {code}. Choose another code or range.");
                    return Err(io::Error::other(message));
                }
                ExportSelection::ExitCodes { .. } => return Err(io::Error::other(
                    "No retained commands matched these exit codes. Choose another code or range.",
                )),
                ExportSelection::CommandDuration { .. } => return Err(io::Error::other(
                    "No retained foreground commands have a verified duration in this range. Choose another range.",
                )),
                ExportSelection::ExitCodesAndDuration { .. } => return Err(io::Error::other(
                    "No retained foreground commands match both the exit codes and the verified duration range.",
                )),
                ExportSelection::WorkingDirectory { .. } => return Err(io::Error::other(
                    "No retained foreground commands match this working directory and the selected filters.",
                )),
                _ => {}
            }
        }
        if !selected_ids.is_empty() {
            let found_ids: std::collections::HashSet<_> =
                selected.iter().map(|record| record.id()).collect();
            if found_ids != selected_ids || selected.len() != found_ids.len() {
                return Err(io::Error::other(
                    "A selected block is no longer retained or unique. Select the complete set again; nothing was exported.",
                ));
            }
        }
        // Session order is authoritative. Reverse whole validated blocks,
        // independent of their numeric IDs and the order of individual hits.
        if matches!(selection, ExportSelection::SearchResults { results } if results.newest_first())
        {
            selected.reverse();
        }
        let omitted_records = records.len() - selected.len();
        let mut bytes = selected
            .len()
            .saturating_mul(std::mem::size_of::<OwnedRecord>());
        // Size every string before cloning any record. This is O(record count),
        // not O(output bytes), and bounds both GTK copy work and worker memory.
        for record in &selected {
            let sizes = match record {
                _ if summary => [record.command().len(), 0, 0, 0, 0],
                BackendRecordRef::Block(r) => [
                    r.prompt.len(),
                    r.cmd.len(),
                    r.output.len(),
                    r.cmd_markup.as_ref().map_or(0, String::len),
                    r.cwd.as_ref().map_or(0, String::len),
                ],
                BackendRecordRef::Metadata {
                    record: r,
                    snapshot,
                } => [
                    r.cmd.len(),
                    r.cwd.as_ref().map_or(0, String::len),
                    snapshot.map_or(0, |s| s.plain.len()),
                    0,
                    0,
                ],
            };
            for size in sizes {
                bytes = bytes.checked_add(size).ok_or_else(too_large)?;
            }
            if bytes > MAX_EXPORT_BYTES {
                return Err(too_large());
            }
        }
        Ok(Self(
            selected
                .into_iter()
                .map(|record| match record {
                    _ if summary => OwnedRecord::Summary(CommandSummary::capture(record)),
                    BackendRecordRef::Block(r) => OwnedRecord::Block(r.clone()),
                    BackendRecordRef::Metadata { record, snapshot } => {
                        OwnedRecord::Metadata(record.clone(), snapshot.cloned())
                    }
                })
                .collect(),
            reviewed.map(|content| ExportMetadata {
                schema_version: 1,
                content,
                included_fields: if summary {
                    "record ID, command, exit status, background and command capture flags"
                } else {
                    "record ID, command, output when retained, exit/lifecycle, timing, directory; Block records also include prompt and display metadata"
                },
                selection: match selection {
                    ExportSelection::Ids { ids } if summary => SelectionMetadata::Ids { count: ids.len() },
                    ExportSelection::TimeRange { .. } if summary => SelectionMetadata::TimeRange,
                    // A tight range can disclose an exact duration. Keep
                    // timing out of summaries, including filter endpoints.
                    ExportSelection::CommandDuration { .. } if summary => SelectionMetadata::CommandDuration,
                    // Keep each command's reported status, but omit the
                    // requested code list and duration bounds together.
                    ExportSelection::ExitCodesAndDuration { .. } if summary => SelectionMetadata::ExitCodesAndDuration,
                    // Never retain the folder query in the worker snapshot.
                    ExportSelection::WorkingDirectory { conditions, .. } => SelectionMetadata::WorkingDirectory {
                        conditions: (!summary).then_some(*conditions),
                    },
                    _ => SelectionMetadata::Range(selection.clone()),
                },
                privacy: ExportPrivacy::Redacted,
                omitted_records,
                redacted_lines: 0,
                redacted_directory_fields: 0,
                truncated_command_records: 0,
                truncated_output_records: 0,
                unavailable_output_records: 0,
                warning: WARNING,
            }),
        ))
    }

    /// CPU-only worker phase. The returned immutable snapshot is exactly what
    /// preview and Save consume; the live history is never touched.
    pub(crate) fn prepare(
        mut self,
        privacy: ExportPrivacy,
        format: SessionExportFormat,
    ) -> io::Result<PreparedExport> {
        let metadata = self
            .1
            .as_mut()
            .ok_or_else(|| io::Error::other("preview requires selection metadata"))?;
        metadata.privacy = privacy;
        let redacted = privacy == ExportPrivacy::Redacted;
        for record in &mut self.0 {
            let (command, exact, truncated) = match record {
                OwnedRecord::Summary(r) => {
                    (&mut r.cmd, Some(&mut r.command_exact), r.command_truncated)
                }
                OwnedRecord::Block(r) => {
                    metadata.truncated_output_records += usize::from(r.output_head_dropped);
                    if redacted {
                        metadata.redacted_lines += redact(&mut r.prompt);
                        metadata.redacted_lines += redact(&mut r.output);
                        if let Some(markup) = r.cmd_markup.as_mut() {
                            metadata.redacted_lines += redact(markup);
                        }
                        metadata.redact_directory(&mut r.cwd);
                    }
                    (&mut r.cmd, Some(&mut r.command_exact), r.command_truncated)
                }
                OwnedRecord::Metadata(r, snapshot) => {
                    if let Some(snapshot) = snapshot {
                        metadata.truncated_output_records += usize::from(snapshot.truncated);
                        if redacted {
                            metadata.redacted_lines += redact(&mut snapshot.plain);
                        }
                    } else {
                        metadata.unavailable_output_records += 1;
                    }
                    if redacted {
                        metadata.redact_directory(&mut r.cwd);
                    }
                    (
                        &mut r.cmd,
                        None,
                        r.command_source == super::CommandTextSource::ScreenAfterTruncation,
                    )
                }
            };
            metadata.truncated_command_records += usize::from(truncated);
            if redacted {
                let removed = redact(command);
                metadata.redacted_lines += removed;
                if let Some(exact) = exact {
                    *exact &= removed == 0;
                }
            }
        }
        let mut writer = PreviewWriter {
            bytes: Vec::new(),
            truncated: false,
        };
        self.write(&mut writer, format, &AtomicUsize::new(0))?;
        let mut preview = String::from_utf8_lossy(&writer.bytes).into_owned();
        if writer.truncated {
            preview.push_str("\n[PREVIEW TRUNCATED at 64 KiB; saved export contains the full selected snapshot]\n");
        }
        Ok(PreparedExport {
            snapshot: self,
            preview,
            truncated: writer.truncated,
        })
    }

    fn write(
        &self,
        writer: &mut dyn Write,
        format: SessionExportFormat,
        completed: &AtomicUsize,
    ) -> io::Result<()> {
        match format {
            SessionExportFormat::Json => {
                if let Some(metadata) = &self.1 {
                    #[derive(serde::Serialize)]
                    struct Envelope<'a> {
                        export_metadata: &'a ExportMetadata,
                        records: &'a [OwnedRecord],
                    }
                    serde_json::to_writer_pretty(
                        writer,
                        &Envelope {
                            export_metadata: metadata,
                            records: &self.0,
                        },
                    )?;
                    completed.fetch_add(self.0.len(), Ordering::Relaxed);
                    return Ok(());
                }
                // SerializeSeq retains serde_json's exact pretty-array format.
                use serde::ser::{SerializeSeq, Serializer};
                let mut serializer = serde_json::Serializer::pretty(writer);
                let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
                for record in &self.0 {
                    sequence.serialize_element(record)?;
                    completed.fetch_add(1, Ordering::Relaxed);
                }
                sequence.end().map_err(io::Error::other)
            }
            SessionExportFormat::Markdown => {
                writeln!(writer, "# Terminal Session Export\n")?;
                if let Some(metadata) = &self.1 {
                    writeln!(writer, "Export metadata (selection, privacy, omissions and truncation):\n```json\n{}\n```\n", serde_json::to_string_pretty(metadata)?)?;
                }
                writeln!(writer, "Total blocks: {}\n", self.0.len())?;
                writeln!(writer, "---\n")?;
                for (index, record) in self.0.iter().enumerate() {
                    writeln!(writer, "## Block #{}\n", index + 1)?;
                    writer.write_all(record.markdown().as_bytes())?;
                    writeln!(writer, "\n---\n")?;
                    completed.fetch_add(1, Ordering::Relaxed);
                }
                Ok(())
            }
        }
    }

    pub(crate) fn start(self, format: SessionExportFormat) -> io::Result<SessionExportJob> {
        let directory = gtk::glib::user_data_dir().join("anvil").join("exports");
        let stamp = gtk::glib::DateTime::now_local()
            .ok()
            .and_then(|now| now.format("%Y%m%d-%H%M%S").ok())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("pid{}", std::process::id()));
        let cancellation = Cancellation::default();
        let completed = Arc::new(AtomicUsize::new(0));
        let total = self.0.len();
        let (tx, result) = std::sync::mpsc::sync_channel(1);
        let cancel = cancellation.clone();
        let progress = completed.clone();
        #[cfg(test)]
        let sync_hook = TEST_SYNC.with(|slot| slot.borrow_mut().take());
        std::thread::Builder::new()
            .name("session-export".into())
            .spawn(move || {
                let write = |writer: &mut dyn Write| self.write(writer, format, &progress);
                #[cfg(test)]
                let outcome = if let Some(sync) = sync_hook {
                    session_export_io::publish_with_sync(
                        &directory,
                        &stamp,
                        format.extension(),
                        &cancel,
                        write,
                        sync,
                    )
                } else {
                    session_export_io::publish(
                        &directory,
                        &stamp,
                        format.extension(),
                        &cancel,
                        write,
                    )
                };
                #[cfg(not(test))]
                let outcome = session_export_io::publish(
                    &directory,
                    &stamp,
                    format.extension(),
                    &cancel,
                    write,
                );
                let _ = tx.send(outcome);
            })?;
        Ok(SessionExportJob {
            cancellation,
            completed,
            total,
            result,
        })
    }
}
pub(crate) struct SessionExportJob {
    pub(crate) cancellation: Cancellation,
    pub(crate) completed: Arc<AtomicUsize>,
    pub(crate) total: usize,
    pub(crate) result: std::sync::mpsc::Receiver<io::Result<PathBuf>>,
}
impl Drop for SessionExportJob {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[allow(dead_code)]
impl TermView {
    /// Export a block by ID to JSON format
    pub fn export_block_json(&self, block_id: u64) -> Option<String> {
        let records = self.render_backend.records();
        records
            .iter()
            .find(|record| record.id() == block_id)
            .map(record_json)
    }

    /// Export a block by ID to Markdown format
    pub fn export_block_markdown(&self, block_id: u64) -> Option<String> {
        let records = self.render_backend.records();
        records
            .iter()
            .find(|record| record.id() == block_id)
            .map(record_markdown)
    }

    /// Export all blocks in the session as JSON
    pub fn export_session_json(&self) -> String {
        let records = self.render_backend.records();
        records_json(&records)
    }

    /// Export all blocks in the session as Markdown
    pub fn export_session_markdown(&self) -> String {
        let records = self.render_backend.records();
        let mut md = String::new();

        md.push_str("# Terminal Session Export\n\n");
        md.push_str(&format!("Total blocks: {}\n\n", records.len()));
        md.push_str("---\n\n");

        for (index, record) in records.iter().enumerate() {
            md.push_str(&format!("## Block #{}\n\n", index + 1));
            md.push_str(&record_markdown(record));
            md.push_str("\n---\n\n");
        }

        md
    }

    /// Capture only owned, bounded data on GTK's thread. All formatting and I/O
    /// run in the worker. Oversized sessions fail rather than silently truncate.
    pub(crate) fn session_export_snapshot(&self) -> io::Result<SessionExportSnapshot> {
        SessionExportSnapshot::capture(&self.render_backend.records())
    }

    pub(crate) fn selected_export_snapshot(
        &self,
        selection: &ExportSelection,
        content: ExportContent,
    ) -> io::Result<SessionExportSnapshot> {
        SessionExportSnapshot::capture_selected(
            &self.render_backend.records(),
            selection,
            Some(content),
        )
    }

    /// Freeze only pane-local IDs. Retention and uniqueness are checked
    /// against the backend at preparation, before any record is copied.
    pub(crate) fn bookmarked_export_ids(&self) -> Option<Vec<u64>> {
        self.bookmarks.bounded_ids(MAX_EXPORT_RECORDS)
    }

    /// Capture the visual selection before an export dialog can change focus.
    /// Keep even retired IDs here so preparation refuses a partial selection.
    pub(crate) fn explicit_export_selection(&self) -> Option<ExportSelection> {
        let mut ids: Vec<_> = if self.unified_navigation.is_some() {
            self.navigated_record_id.get().into_iter().collect()
        } else {
            self.selected_block_ids.borrow().iter().copied().collect()
        };
        ids.sort_unstable();
        (!ids.is_empty()).then_some(ExportSelection::Ids { ids })
    }

    /// Copy a block's content to clipboard (prompt + cmd + output).
    pub fn copy_block_by_id(&self, block_id: u64) {
        let finished = self.finished_blocks.borrow();
        if let Some(block) = finished.iter().find(|b| b.id == block_id) {
            let prompt_text = block.prompt_text.clone();
            let cmd_text = block.cmd_text.clone();
            let output_text = strip_ansi(&block.full_output.borrow());

            let full_text = format!("{}\n{}\n{}", prompt_text, cmd_text, output_text);
            let clipboard = self.root.clipboard();
            clipboard.set_text(&full_text);
        }
    }
}

/// Finalized production record fixture in the real Block backend. No mock
/// serializer, shell execution or user history is involved.
#[cfg(test)]
pub(crate) fn seed_preview_fixture(view: &TermView) {
    let record: super::BlockData = serde_json::from_value(serde_json::json!({
        "id": 9001, "prompt": "SECRET=fixture-native-prompt", "cmd": "TOKEN=fixture-native-command",
        "cmd_markup": "password=fixture-native-markup", "output": "SAFE_NATIVE_EXPORT_MARKER\napi_key=fixture-native-output\n",
        "cwd": "/home/fixture-native-directory", "exit_code": 1, "estimated_height": 20, "line_count": 2,
        "completion_provenance":"shell_reported", "start_mark_seen":true,
        "start_time_ms":100, "end_time_ms":200, "duration_ms":100
    })).unwrap();
    let mut second = record.clone();
    second.id = 9002;
    second.exit_code = Some(0);
    second.start_time_ms = Some(300);
    second.end_time_ms = Some(2_300);
    second.duration_ms = Some(2_000);
    second.cwd = Some("/work/Beam Project/src".into());
    second.cmd = "echo second safe record".into();
    second.output = "SECOND_RECORD_MARKER".into();
    view.block_data.borrow_mut().extend([record, second]);
}

#[cfg(test)]
pub(crate) fn set_preview_selection_fixture(view: &TermView, ids: &[u64]) {
    *view.selected_block_ids.borrow_mut() = ids.iter().copied().collect();
}

#[cfg(test)]
mod tests {
    use super::{
        export_file_name, markdown_fence, metadata_record_export, metadata_record_markdown,
        records_json, BackendRecords, SessionExportFormat,
    };
    use crate::block_view::{CompletedCommandRecord, UnifiedZoneStore, ZoneOutputSnapshot};
    use std::cell::RefCell;

    #[test]
    fn selected_redacted_export_has_metadata_and_never_mutates_history() {
        use super::{ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        let mut record = metadata_record(1);
        record.cmd = "TOKEN=fixture-secret-command".into();
        record.cwd = Some("/private/fixture-directory".into());
        store.records.push_back(record);
        store.records.push_back(metadata_record(2));
        store.insert_snapshot(
            1,
            ZoneOutputSnapshot {
                plain: "safe error\nAuthorization: Bearer fixture-secret-output\n".into(),
                truncated: true,
            },
        );
        let store = RefCell::new(store);
        let before = records_json(&BackendRecords::Metadata(store.borrow()));
        for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
            let snapshot = SessionExportSnapshot::capture_selected(
                &BackendRecords::Metadata(store.borrow()),
                &ExportSelection::Ids { ids: vec![1] },
                Some(super::ExportContent::Full),
            )
            .unwrap();
            let prepared = snapshot.prepare(ExportPrivacy::Redacted, format).unwrap();
            let mut bytes = Vec::new();
            prepared
                .snapshot
                .write(&mut bytes, format, &super::AtomicUsize::new(0))
                .unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert_eq!(text, prepared.preview);
            assert_eq!(prepared.clipboard_text().unwrap(), text);
            for secret in [
                "fixture-secret-command",
                "fixture-secret-output",
                "fixture-directory",
            ] {
                assert!(!text.contains(secret), "{secret}");
            }
            assert!(text.contains("safe error"));
            if format == SessionExportFormat::Json {
                let json: serde_json::Value = serde_json::from_str(&text).unwrap();
                assert_eq!(json["export_metadata"]["privacy"], "redacted");
                assert_eq!(json["export_metadata"]["omitted_records"], 1);
                assert_eq!(json["export_metadata"]["truncated_output_records"], 1);
                assert_eq!(json["records"].as_array().unwrap().len(), 1);
            }
        }
        let snapshot = SessionExportSnapshot::capture_selected(
            &BackendRecords::Metadata(store.borrow()),
            &ExportSelection::All,
            Some(super::ExportContent::Full),
        )
        .unwrap();
        let original = snapshot
            .prepare(ExportPrivacy::Original, SessionExportFormat::Json)
            .unwrap();
        assert!(original.preview.contains("fixture-secret-command"));
        assert!(original.preview.contains("fixture-secret-output"));
        assert!(original.preview.contains("fixture-directory"));
        assert_eq!(
            before,
            records_json(&BackendRecords::Metadata(store.borrow()))
        );
    }

    #[test]
    fn failed_session_selection_preserves_repeated_failures_and_skips_non_failures() {
        use super::{ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        for (id, code) in [
            (1, Some(0)),
            (2, None),
            (3, Some(130)),
            (4, Some(148)),
            (5, Some(1)),
        ] {
            let mut record = metadata_record(id);
            record.exit_code = code;
            record.is_background = id == 5;
            store.records.push_back(record);
        }
        let store = RefCell::new(store);
        let capture = || {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Metadata(store.borrow()),
                &ExportSelection::Failed,
                Some(super::ExportContent::Full),
            )
        };
        assert!(capture().is_err(), "must not fall back to all commands");
        for id in [19, 6] {
            store.borrow_mut().records.push_back(metadata_record(id));
        }
        store.borrow_mut().insert_snapshot(
            19,
            ZoneOutputSnapshot {
                plain: "first error\nTOKEN=private-value\n".into(),
                truncated: false,
            },
        );
        for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
            let snapshot = capture().unwrap();
            assert_eq!(snapshot.record_count(), 2);
            let prepared = snapshot.prepare(ExportPrivacy::Redacted, format).unwrap();
            let text = &prepared.preview;
            assert!(!text.contains("private-value"));
            assert!(text.contains("first error"));
            assert!(text.contains("\"kind\": \"failed\""));
            if format == SessionExportFormat::Json {
                let json: serde_json::Value = serde_json::from_str(text).unwrap();
                assert_eq!(json["export_metadata"]["omitted_records"], 5);
                assert_eq!(json["export_metadata"]["unavailable_output_records"], 1);
                assert_eq!(json["records"][0]["id"], 19);
                assert_eq!(json["records"][1]["id"], 6);
            }
        }
        // The same command can occur many times, each with a unique record ID.
        // Reject over-budget selections instead of saving a misleading prefix.
        store
            .borrow_mut()
            .records
            .extend((100..100 + super::MAX_EXPORT_RECORDS as u64).map(metadata_record));
        assert!(capture().is_err());
    }

    #[test]
    fn exact_exit_selection_preserves_retries_and_reported_interruptions() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};

        let mut store = UnifiedZoneStore::new();
        for (id, code) in [
            (8, Some(101)),
            (2, Some(130)),
            (9, None),
            (4, Some(101)),
            (5, Some(0)),
            (7, Some(0)),
            (3, Some(255)),
        ] {
            let mut record = metadata_record(id);
            record.exit_code = code;
            record.is_background = id == 5;
            store.records.push_back(record);
        }
        let store = RefCell::new(store);
        let capture = |code, content| {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Metadata(store.borrow()),
                &ExportSelection::ExitCode { code },
                Some(content),
            )
        };
        for (code, ids) in [
            (0, vec![7]),
            (101, vec![8, 4]),
            (130, vec![2]),
            (255, vec![3]),
        ] {
            for content in [ExportContent::Full, ExportContent::CommandSummary] {
                let prepare = |format| {
                    capture(code, content)
                        .unwrap()
                        .prepare(ExportPrivacy::Redacted, format)
                        .unwrap()
                };
                let json = prepare(SessionExportFormat::Json);
                let data: serde_json::Value =
                    serde_json::from_str(json.clipboard_text().unwrap()).unwrap();
                let records = data["records"].as_array().unwrap();
                let actual: Vec<_> = records
                    .iter()
                    .map(|row| row["id"].as_u64().unwrap())
                    .collect();
                assert_eq!(actual, ids);
                assert!(records.iter().all(|row| row["exit_code"] == code));
                let meta = &data["export_metadata"];
                assert_eq!(
                    meta["selection"],
                    serde_json::json!({"kind": "exit_code", "code": code})
                );
                assert_eq!(meta["omitted_records"], 7 - ids.len());
                let md = prepare(SessionExportFormat::Markdown);
                let metadata = md
                    .clipboard_text()
                    .unwrap()
                    .split("```")
                    .nth(1)
                    .unwrap()
                    .strip_prefix("json\n")
                    .unwrap();
                assert_eq!(
                    &serde_json::from_str::<serde_json::Value>(metadata).unwrap(),
                    meta
                );
            }
        }
        assert!(capture(1, ExportContent::Full).is_err());

        let capture_list = |input| {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Metadata(store.borrow()),
                &ExportSelection::by_exit(input).unwrap(),
                Some(ExportContent::CommandSummary),
            )
        };
        assert!(capture_list("1,126-127").is_err());
        assert!(matches!(
            ExportSelection::by_exit("101,101-101"),
            Ok(ExportSelection::ExitCode { code: 101 })
        ));
        let report = capture_list("130、100-101,101,0")
            .unwrap()
            .prepare(ExportPrivacy::Redacted, SessionExportFormat::Json)
            .unwrap();
        let data: serde_json::Value =
            serde_json::from_str(report.clipboard_text().unwrap()).unwrap();
        assert_eq!(
            data["export_metadata"]["selection"],
            serde_json::json!({"kind":"exit_codes","codes":[0,100,101,130]})
        );
        assert_eq!(
            data["records"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [8, 2, 4, 7]
        );

        // Even contradictory imported status values cannot expand the UI domain.
        for code in [-1, 256] {
            let mut record = metadata_record(100);
            record.exit_code = Some(code);
            store.borrow_mut().records.push_back(record);
            assert!(capture(code, ExportContent::Full).is_err());
        }
    }

    #[test]
    fn duration_export_uses_only_verified_foreground_timings_and_hides_summary_bounds() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        use crate::block_view::CompletionProvenance;

        let mut store = UnifiedZoneStore::new();
        for (id, ms) in [
            (9, Some(500)),
            (2, Some(999)),
            (3, Some(999)),
            (4, Some(999)),
            (5, None),
            (6, Some(2001)),
            (7, Some(499)),
            (1, Some(2000)),
            (8, Some(0)),
        ] {
            let mut record = metadata_record(id);
            record.duration_ms = ms;
            record.end_time_ms = ms.map(|value| value + 10);
            match id {
                1 => record.completion_provenance = CompletionProvenance::JournalRecovered,
                2 => record.is_background = true,
                3 => record.start_mark_seen = false,
                4 => record.completion_provenance = CompletionProvenance::BoundaryInferred,
                _ => {}
            }
            store.records.push_back(record);
        }
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        let before = records_json(&records);
        let capture = |input, content| {
            SessionExportSnapshot::capture_selected(
                &records,
                &ExportSelection::by_duration(input).unwrap(),
                Some(content),
            )
        };
        for content in [ExportContent::Full, ExportContent::CommandSummary] {
            assert!(capture("999..999", content).is_err());
            assert_eq!(capture("..0", content).unwrap().record_count(), 1);
            assert_eq!(capture("2s", content).unwrap().record_count(), 2);
            for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
                let prepared = capture("500ms..2s", content)
                    .unwrap()
                    .prepare(ExportPrivacy::Redacted, format)
                    .unwrap();
                let text = prepared.clipboard_text().unwrap();
                assert!(text.contains("\"kind\": \"command_duration\""));
                assert_eq!(text.contains("\"min_ms\": 500"), content.is_full());
                assert_eq!(text.contains("\"max_ms\": 2000"), content.is_full());
                if format == SessionExportFormat::Markdown {
                    assert_eq!(text.contains("**Duration:**"), content.is_full());
                    assert!(text.contains("Total blocks: 2"));
                    continue;
                }
                let json: serde_json::Value = serde_json::from_str(text).unwrap();
                assert_eq!(json["export_metadata"]["omitted_records"], 7);
                assert_eq!(json["records"].as_array().unwrap().len(), 2);
                assert_eq!(json["records"][0]["id"], 9);
                assert_eq!(json["records"][1]["id"], 1);
                if content.is_full() {
                    assert_eq!(json["records"][1]["duration_ms"], 2000);
                } else {
                    assert_eq!(
                        json["export_metadata"]["selection"],
                        serde_json::json!({"kind":"command_duration"})
                    );
                    assert!(!text.contains("duration_ms") && !text.contains("time_ms"));
                }
            }
        }
        assert_eq!(records_json(&records), before);
    }

    #[test]
    fn combined_export_intersects_status_and_trusted_duration_on_each_attempt() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        use crate::block_view::CompletionProvenance;

        let mut store = UnifiedZoneStore::new();
        for (id, code, ms) in [
            (9, Some(101), Some(500)),
            (2, Some(101), Some(1000)),
            (3, Some(101), Some(1000)),
            (4, Some(101), Some(1000)),
            (5, Some(101), None),
            (6, None, Some(1000)),
            (7, Some(0), Some(1000)),
            (8, Some(101), Some(2001)),
            (1, Some(130), Some(2000)),
        ] {
            let mut record = metadata_record(id);
            record.exit_code = code;
            record.duration_ms = ms;
            record.end_time_ms = ms.map(|value| value + 10);
            match id {
                1 => record.completion_provenance = CompletionProvenance::JournalRecovered,
                2 => record.is_background = true,
                3 => record.start_mark_seen = false,
                4 => record.completion_provenance = CompletionProvenance::BoundaryInferred,
                _ => {}
            }
            store.records.push_back(record);
        }
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        let before = records_json(&records);
        let combined = ExportSelection::by_exit_and_duration;
        for content in [ExportContent::Full, ExportContent::CommandSummary] {
            let capture = |selection| {
                SessionExportSnapshot::capture_selected(&records, &selection, Some(content))
            };
            // Each filter alone has hits, but no verified 101 lasted exactly 1 s.
            assert!(capture(ExportSelection::by_exit("101").unwrap()).is_ok());
            assert!(capture(ExportSelection::by_duration("1s..1s").unwrap()).is_ok());
            assert!(capture(combined("101", "1s..1s").unwrap()).is_err());
            assert_eq!(
                capture(combined("0-255", "1s..1s").unwrap())
                    .unwrap()
                    .record_count(),
                1
            );
            for privacy in [ExportPrivacy::Original, ExportPrivacy::Redacted] {
                let prepare = |format| {
                    capture(combined("130、100-101,101", "500ms..2s").unwrap())
                        .unwrap()
                        .prepare(privacy, format)
                        .unwrap()
                };
                let json = prepare(SessionExportFormat::Json);
                assert_eq!(
                    json.clipboard_text().is_ok(),
                    privacy == ExportPrivacy::Redacted
                );
                let data: serde_json::Value = serde_json::from_str(&json.preview).unwrap();
                let meta = &data["export_metadata"];
                let rows = data["records"].as_array().unwrap();
                assert_eq!(meta["omitted_records"], 7);
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[0]["id"], 9);
                assert_eq!(rows[0]["exit_code"], 101);
                assert_eq!(rows[1]["id"], 1);
                assert_eq!(rows[1]["exit_code"], 130);
                let expected = if content.is_full() {
                    serde_json::json!({
                        "kind":"exit_codes_and_duration", "codes":[100,101,130],
                        "min_ms":500, "max_ms":2000
                    })
                } else {
                    assert!(
                        !json.preview.contains("duration_ms") && !json.preview.contains("time_ms")
                    );
                    serde_json::json!({"kind":"exit_codes_and_duration"})
                };
                assert_eq!(meta["selection"], expected);
                let md = prepare(SessionExportFormat::Markdown);
                let preamble = md
                    .preview
                    .split("```")
                    .nth(1)
                    .unwrap()
                    .strip_prefix("json\n")
                    .unwrap();
                assert_eq!(
                    &serde_json::from_str::<serde_json::Value>(preamble).unwrap(),
                    meta
                );
                assert_eq!(md.preview.contains("**Duration:**"), content.is_full());
                assert!(md.preview.contains("**Exit Code:** 130"));
            }
        }
        assert_eq!(records_json(&records), before);
    }

    #[test]
    fn directory_export_filters_each_attempt_and_never_publishes_the_query() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        let query = "Beam Project/项目";
        let folder = Some("/work/Beam Project/项目/src");
        for (id, cwd, code, ms) in [
            (9, folder, Some(101), 500),
            (1, Some("/tmp/Beam Project/项目"), Some(101), 2000),
            (3, folder, Some(0), 1000),
            (4, folder, Some(101), 1000),
            (5, folder, None, 1000),
            (6, folder, Some(101), 1000),
            (7, None, Some(101), 1000),
            (8, Some("/work/beam Project/项目"), Some(101), 1000),
        ] {
            let mut record = metadata_record(id);
            record.cwd = cwd.map(str::to_owned);
            record.exit_code = code;
            record.duration_ms = Some(ms);
            record.end_time_ms = Some(10 + ms);
            record.start_mark_seen = id != 4;
            record.is_background = id == 6;
            store.records.push_back(record);
        }
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        let before = records_json(&records);
        for content in [ExportContent::Full, ExportContent::CommandSummary] {
            let capture = |codes, duration| {
                SessionExportSnapshot::capture_selected(
                    &records,
                    &ExportSelection::by_directory(query, codes, duration).unwrap(),
                    Some(content),
                )
            };
            assert_eq!(capture("", "").unwrap().record_count(), 5);
            assert_eq!(capture("101", "").unwrap().record_count(), 3);
            assert_eq!(capture("", "1s..1s").unwrap().record_count(), 2);
            let error = capture("101", "1s..1s").err().unwrap().to_string();
            assert!(error.contains("No retained foreground commands") && !error.contains(query));
            for privacy in [ExportPrivacy::Redacted, ExportPrivacy::Original] {
                let prepare = |format| {
                    capture("101,100", "500ms..2s")
                        .unwrap()
                        .prepare(privacy, format)
                        .unwrap()
                };
                let json = prepare(SessionExportFormat::Json);
                let data: serde_json::Value = serde_json::from_str(&json.preview).unwrap();
                let meta = &data["export_metadata"];
                assert_eq!(meta["omitted_records"], 6);
                assert_eq!(data["records"][0]["id"], 9);
                assert_eq!(data["records"][1]["id"], 1);
                let expected = if content.is_full() {
                    serde_json::json!({
                        "kind":"working_directory", "codes":[100,101], "min_ms":500, "max_ms":2000
                    })
                } else {
                    serde_json::json!({"kind":"working_directory"})
                };
                assert_eq!(meta["selection"], expected);
                let md = prepare(SessionExportFormat::Markdown);
                let preamble = md
                    .preview
                    .split("```")
                    .nth(1)
                    .unwrap()
                    .strip_prefix("json\n")
                    .unwrap();
                assert_eq!(
                    &serde_json::from_str::<serde_json::Value>(preamble).unwrap(),
                    meta
                );
                // Only the actual cwd in a full Original record can contain the query.
                let keep_cwd = content.is_full() && privacy == ExportPrivacy::Original;
                for report in [json, md] {
                    assert_eq!(report.preview.contains(query), keep_cwd);
                    assert_eq!(
                        report.clipboard_text().is_ok(),
                        privacy == ExportPrivacy::Redacted
                    );
                }
            }
        }
        assert_eq!(records_json(&records), before);
    }

    #[test]
    fn directory_scan_counts_nonmatches_and_never_returns_a_partial_selection() {
        use super::{ExportContent, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        let mut first = metadata_record(1);
        first.cwd = Some("x".into());
        let mut large = metadata_record(2);
        large.cwd = Some("a".repeat(super::MAX_EXPORT_BYTES - 1));
        store.records.extend([first, large]);
        let store = RefCell::new(store);
        let capture = |content| {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Metadata(store.borrow()),
                &ExportSelection::by_directory("x", "", "").unwrap(),
                Some(content),
            )
        };
        assert_eq!(capture(ExportContent::Full).unwrap().record_count(), 1);
        let mut last = metadata_record(3);
        last.cwd = Some("a".into());
        store.borrow_mut().records.push_back(last);
        for content in [ExportContent::Full, ExportContent::CommandSummary] {
            assert_eq!(
                capture(content).err().unwrap().to_string(),
                super::DIRECTORY_SCAN_ERROR
            );
        }
    }

    #[test]
    fn block_duration_export_does_not_infer_time_or_admit_background_output() {
        use super::{ExportContent, ExportSelection, SessionExportSnapshot};
        let block: crate::block_view::BlockData = serde_json::from_value(serde_json::json!({
            "id": 1, "prompt":"", "cmd":"build", "output":"", "estimated_height":20, "line_count":1,
            "completion_provenance":"shell_reported", "start_mark_seen":true,
            "start_time_ms":100, "end_time_ms":600, "duration_ms":500, "exit_code":0,
            "cwd":"/work/Beam Project"
        }))
        .unwrap();
        let mut background = block.clone();
        background.cmd.clear();
        let mut unknown = block.clone();
        unknown.duration_ms = None;
        let mut inferred = block.clone();
        inferred.start_mark_seen = false;
        let blocks = RefCell::new(std::collections::VecDeque::from([
            background, unknown, inferred,
        ]));
        let capture = |selection| {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Blocks(blocks.borrow()),
                selection,
                Some(ExportContent::Full),
            )
        };
        let duration = ExportSelection::by_duration("0.5s..500").unwrap();
        let combined = ExportSelection::by_exit_and_duration("0", "0.5s..500").unwrap();
        let directory = ExportSelection::by_directory("Beam Project", "", "").unwrap();
        let filtered = ExportSelection::by_directory("Beam Project", "0", "500ms").unwrap();
        assert_eq!(capture(&directory).unwrap().record_count(), 2);
        assert!(capture(&filtered).is_err());
        assert!(capture(&duration).is_err() && capture(&combined).is_err());
        blocks.borrow_mut().push_back(block);
        assert_eq!(capture(&duration).unwrap().record_count(), 1);
        assert_eq!(capture(&combined).unwrap().record_count(), 1);
        assert_eq!(capture(&filtered).unwrap().record_count(), 1);
    }

    #[test]
    fn filtered_capture_budget_counts_only_selected_records_and_authoritative_time() {
        use super::{ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        store.records.push_back(metadata_record(1));
        let mut large = metadata_record(2);
        large.cmd = "x".repeat(super::MAX_EXPORT_BYTES);
        store.records.push_back(large);
        let mut unknown = metadata_record(3);
        unknown.completion_provenance = crate::block_view::CompletionProvenance::BoundaryInferred;
        store.records.push_back(unknown);
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        assert!(SessionExportSnapshot::capture(&records).is_err());
        let selected = SessionExportSnapshot::capture_selected(
            &records,
            &ExportSelection::Ids { ids: vec![1] },
            Some(super::ExportContent::Full),
        )
        .unwrap();
        assert_eq!(selected.0.len(), 1);
        drop(records);
        store.borrow_mut().records.remove(1);
        let selected = SessionExportSnapshot::capture_selected(
            &BackendRecords::Metadata(store.borrow()),
            &ExportSelection::TimeRange {
                start_ms: 10,
                end_ms: 10,
            },
            Some(super::ExportContent::Full),
        )
        .unwrap();
        assert_eq!(selected.0.len(), 1);
        assert_eq!(selected.1.unwrap().omitted_records, 1);
    }

    #[test]
    fn search_results_export_whole_blocks_in_both_session_orders_including_background() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        use crate::block_view::export_policy::SearchResults;

        let mut store = UnifiedZoneStore::new();
        let mut blocks = std::collections::VecDeque::new();
        // Neither numeric ID order nor the order of hits is session order.
        for id in [30, 1, 99, 2] {
            let mut record = metadata_record(id);
            let output = if id == 2 {
                record.is_background = true;
                record.cmd.clear();
                record.exit_code = None;
                "background message\nTOKEN=private-value\n"
            } else {
                record.cmd = format!("echo marker-{id}");
                "another line\n"
            };
            blocks.push_back(
                serde_json::from_value(serde_json::json!({
                    "id": id, "prompt": "", "cmd": record.cmd, "output": output,
                    "exit_code": record.exit_code, "estimated_height": 20, "line_count": 2
                }))
                .unwrap(),
            );
            store.records.push_back(record);
            store.insert_snapshot(
                id,
                ZoneOutputSnapshot {
                    plain: output.into(),
                    truncated: false,
                },
            );
        }
        let blocks = RefCell::new(blocks);
        let store = RefCell::new(store);
        let results = SearchResults::from_rows([2, 30, 2, 99]).unwrap();
        for records in [
            BackendRecords::Blocks(blocks.borrow()),
            BackendRecords::Metadata(store.borrow()),
        ] {
            let before = records_json(&records);
            for (content, newest_first) in [
                (ExportContent::Full, false),
                (ExportContent::Full, true),
                (ExportContent::CommandSummary, false),
                (ExportContent::CommandSummary, true),
            ] {
                let selection = ExportSelection::SearchResults {
                    results: results.clone().with_newest_first(newest_first),
                };
                for privacy in [ExportPrivacy::Original, ExportPrivacy::Redacted] {
                    let prepare = |format| {
                        SessionExportSnapshot::capture_selected(&records, &selection, Some(content))
                            .unwrap()
                            .prepare(privacy, format)
                            .unwrap()
                    };
                    let json = prepare(SessionExportFormat::Json);
                    let md = prepare(SessionExportFormat::Markdown);
                    let data: serde_json::Value = serde_json::from_str(&json.preview).unwrap();
                    let rows = data["records"].as_array().unwrap();
                    let expected = if newest_first {
                        [2, 99, 30]
                    } else {
                        [30, 99, 2]
                    };
                    assert_eq!(rows.len(), expected.len());
                    for (row, id) in rows.iter().zip(expected) {
                        assert_eq!(row["id"], id);
                    }
                    if content == ExportContent::CommandSummary {
                        assert_eq!(
                            rows[if newest_first { 0 } else { 2 }]["is_background"],
                            true
                        );
                    }
                    let meta = &data["export_metadata"];
                    assert_eq!(meta["omitted_records"], 1);
                    let mut scope = serde_json::json!({
                        "kind": "search_results", "displayed_rows": 4, "unique_blocks": 3, "at_limit": false
                    });
                    if newest_first {
                        scope["order"] = "newest_first".into();
                    }
                    assert_eq!(meta["selection"], scope);
                    let marker_30 = md.preview.find("marker-30").unwrap();
                    let marker_99 = md.preview.find("marker-99").unwrap();
                    assert_eq!(marker_99 < marker_30, newest_first);
                    let header = md
                        .preview
                        .split("```")
                        .nth(1)
                        .unwrap()
                        .strip_prefix("json\n")
                        .unwrap();
                    assert_eq!(
                        &serde_json::from_str::<serde_json::Value>(header).unwrap(),
                        meta
                    );
                    for report in [json, md] {
                        let text = &report.preview;
                        assert!(text.contains("marker-30") && !text.contains("marker-1"));
                        assert_eq!(text.contains("background message"), content.is_full());
                        assert_eq!(text.contains("another line"), content.is_full());
                        assert_eq!(
                            text.contains("private-value"),
                            content.is_full() && privacy == ExportPrivacy::Original
                        );
                        assert_eq!(
                            report.clipboard_text().is_ok(),
                            privacy == ExportPrivacy::Redacted
                        );
                    }
                }
            }
            assert_eq!(records_json(&records), before);
        }
    }

    #[test]
    fn search_results_refuse_lost_or_ambiguous_records_without_partial_output() {
        use super::{ExportContent, ExportSelection, SessionExportSnapshot};
        use crate::block_view::export_policy::SearchResults;

        let store = RefCell::new(UnifiedZoneStore::new());
        let assert_rejected = || {
            for newest_first in [false, true] {
                let results = SearchResults::from_rows([2, 30, 2])
                    .unwrap()
                    .with_newest_first(newest_first);
                assert!(SessionExportSnapshot::capture_selected(
                    &BackendRecords::Metadata(store.borrow()),
                    &ExportSelection::SearchResults { results },
                    Some(ExportContent::Full),
                )
                .is_err());
            }
        };
        assert_rejected();
        store.borrow_mut().records.push_back(metadata_record(2));
        assert_rejected();
        // Two retained copies of one ID cannot substitute for a missing ID.
        store.borrow_mut().records.push_back(metadata_record(2));
        assert_rejected();
        store.borrow_mut().records.push_back(metadata_record(30));
        assert_rejected();
    }

    #[test]
    fn bookmarked_export_keeps_session_order_and_checks_every_retained_id() {
        use super::{ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let store = RefCell::new(UnifiedZoneStore::new());
        for id in [30, 1, 2] {
            let mut record = metadata_record(id);
            record.cmd = format!("echo marker-{id}");
            store.borrow_mut().records.push_back(record);
        }
        store.borrow_mut().insert_snapshot(
            2,
            ZoneOutputSnapshot {
                plain: "retained output\nTOKEN=private-value\n".into(),
                truncated: false,
            },
        );
        let capture = |ids| {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Metadata(store.borrow()),
                &ExportSelection::Bookmarked { ids },
                Some(super::ExportContent::Full),
            )
        };
        for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
            let snapshot = capture(vec![2, 30]).unwrap();
            assert_eq!(snapshot.record_count(), 2);
            let prepared = snapshot.prepare(ExportPrivacy::Redacted, format).unwrap();
            let text = &prepared.preview;
            assert!(text.contains("\"kind\": \"bookmarked\""));
            assert!(text.find("marker-30").unwrap() < text.find("marker-2").unwrap());
            assert!(!text.contains("marker-1"));
            assert!(text.contains("retained output"));
            assert!(!text.contains("private-value"));
            if format == SessionExportFormat::Json {
                let json: serde_json::Value = serde_json::from_str(text).unwrap();
                assert_eq!(json["export_metadata"]["omitted_records"], 1);
                assert_eq!(json["export_metadata"]["unavailable_output_records"], 1);
            }
        }
        for ids in [vec![], vec![2, 2], vec![30, 99]] {
            assert!(capture(ids).is_err());
        }
        // A duplicate in the backend cannot stand in for a missing record.
        store.borrow_mut().records.push_back(metadata_record(2));
        assert!(capture(vec![2, 30]).is_err());
        assert!(capture(vec![2, 99]).is_err());
    }

    #[test]
    fn selected_export_refuses_missing_or_duplicate_ids_without_partial_output() {
        use super::{ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        store.records.push_back(metadata_record(30));
        store.records.push_back(metadata_record(2));
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        for ids in [vec![30, 99], vec![30, 30], Vec::new()] {
            assert!(SessionExportSnapshot::capture_selected(
                &records,
                &ExportSelection::Ids { ids },
                Some(super::ExportContent::Full),
            )
            .is_err());
        }
        let prepared = SessionExportSnapshot::capture_selected(
            &records,
            &ExportSelection::Ids { ids: vec![2, 30] },
            Some(super::ExportContent::Full),
        )
        .unwrap()
        .prepare(ExportPrivacy::Original, SessionExportFormat::Json)
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&prepared.preview).unwrap();
        assert_eq!(json["records"][0]["id"], 30);
        assert_eq!(json["records"][1]["id"], 2);
        assert_eq!(json["records"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn block_preview_redacts_every_text_field_and_marks_capture_loss() {
        use super::{ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let block: crate::block_view::BlockData = serde_json::from_value(serde_json::json!({
            "id": 1, "prompt": "SECRET=fixture-prompt", "cmd": "TOKEN=fixture-command", "cmd_markup": "password=fixture-markup",
            "output": "api_key=fixture-output", "exit_code": 1, "estimated_height": 20, "line_count": 1,
            "cwd": "/fixture-directory", "command_truncated":true,"output_head_dropped":true
        })).unwrap();
        let blocks = RefCell::new(std::collections::VecDeque::from([block]));
        let before = records_json(&BackendRecords::Blocks(blocks.borrow()));
        for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
            let prepared = SessionExportSnapshot::capture_selected(
                &BackendRecords::Blocks(blocks.borrow()),
                &ExportSelection::All,
                Some(super::ExportContent::Full),
            )
            .unwrap()
            .prepare(ExportPrivacy::Redacted, format)
            .unwrap();
            for secret in [
                "fixture-prompt",
                "fixture-command",
                "fixture-markup",
                "fixture-output",
                "fixture-directory",
            ] {
                assert!(!prepared.preview.contains(secret));
            }
            assert!(prepared.preview.contains("truncated_command_records"));
            assert!(prepared.preview.contains("truncated_output_records"));
        }
        assert_eq!(
            before,
            records_json(&BackendRecords::Blocks(blocks.borrow()))
        );
    }

    #[test]
    fn unified_command_summary_preserves_identity_without_snapshot_or_directory_data() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        let mut first = metadata_record(93);
        first.cmd = "echo safe\nTOKEN=do-not-share".into();
        first.exit_code = None;
        let mut second = metadata_record(6);
        second.command_source = crate::block_view::CommandTextSource::ScreenAfterTruncation;
        second.cmd = "cat <<'EOF'\n```\nEOF".into();
        let mut background = metadata_record(4);
        background.is_background = true;
        background.cmd = "background-placeholder".into();
        store
            .records
            .extend([first, second, background, metadata_record(5)]);
        store.insert_snapshot(
            93,
            ZoneOutputSnapshot {
                plain: "output-marker".into(),
                truncated: true,
            },
        );
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        let before = records_json(&records);
        let capture = |ids| {
            SessionExportSnapshot::capture_selected(
                &records,
                &ExportSelection::Bookmarked { ids },
                Some(ExportContent::CommandSummary),
            )
        };
        assert!(capture(vec![6, 404]).is_err());
        for privacy in [ExportPrivacy::Original, ExportPrivacy::Redacted] {
            for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
                let prepared = capture(vec![4, 6, 93])
                    .unwrap()
                    .prepare(privacy, format)
                    .unwrap();
                let mut saved = Vec::new();
                prepared
                    .snapshot
                    .write(&mut saved, format, &super::AtomicUsize::new(0))
                    .unwrap();
                let text = prepared.preview;
                assert_eq!(text.as_bytes(), saved);
                assert!(text.contains("echo safe"));
                let original = privacy == ExportPrivacy::Original;
                assert_eq!(text.contains("do-not-share"), original);
                for excluded in [
                    "/work",
                    "output-marker",
                    "background-placeholder",
                    "cargo test",
                ] {
                    assert!(!text.contains(excluded));
                }
                if format == SessionExportFormat::Markdown {
                    assert!(text.contains("````\ncat <<'EOF'\n```\nEOF\n````"));
                    assert!(text.contains("Record #4 · Background"));
                    assert!(text.contains("**Exit Code:** unknown"));
                    assert!(!text.contains("**Output:**"));
                    continue;
                }
                let json: serde_json::Value = serde_json::from_str(&text).unwrap();
                let meta = &json["export_metadata"];
                assert_eq!(meta["content"], "command_summary");
                assert_eq!(meta["redacted_lines"], usize::from(!original));
                assert_eq!(meta["redacted_directory_fields"], 0);
                assert_eq!(meta["truncated_command_records"], 1);
                assert_eq!(meta["truncated_output_records"], 0);
                assert_eq!(meta["unavailable_output_records"], 0);
                assert_eq!(meta["omitted_records"], 1);
                let rows = json["records"].as_array().unwrap();
                assert_eq!(rows.len(), 3);
                assert_eq!(rows[0]["id"], 93);
                assert_eq!(rows[0]["command_exact"], original);
                assert!(rows[0]["exit_code"].is_null());
                assert_eq!(rows[1]["id"], 6);
                assert_eq!(rows[1]["command_truncated"], true);
                assert_eq!(
                    rows[2],
                    serde_json::json!({
                        "id": 4, "is_background":true, "cmd":"", "exit_code":null,
                        "command_exact":false, "command_truncated":false
                    })
                );
                for row in rows {
                    assert_eq!(row.as_object().unwrap().len(), 6);
                }
            }
        }
        let full = SessionExportSnapshot::capture_selected(
            &records,
            &ExportSelection::Ids { ids: vec![6] },
            Some(ExportContent::Full),
        )
        .unwrap()
        .prepare(ExportPrivacy::Original, SessionExportFormat::Json)
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&full.preview).unwrap();
        assert_eq!(json["export_metadata"]["truncated_command_records"], 1);
        assert!(json["export_metadata"].get("content").is_none());
        assert_eq!(
            json["export_metadata"]["selection"],
            serde_json::json!({"kind":"ids","ids":[6]})
        );
        assert_eq!(records_json(&records), before);
    }

    #[test]
    fn time_bounds_filter_summaries_without_becoming_exported_timestamps() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        let mut later = metadata_record(2);
        later.start_time_ms = Some(20);
        store.records.extend([metadata_record(1), later]);
        let store = RefCell::new(store);
        let records = BackendRecords::Metadata(store.borrow());
        let range = ExportSelection::TimeRange {
            start_ms: 10,
            end_ms: 19,
        };
        for content in [ExportContent::Full, ExportContent::CommandSummary] {
            let prepared = SessionExportSnapshot::capture_selected(&records, &range, Some(content))
                .unwrap()
                .prepare(ExportPrivacy::Original, SessionExportFormat::Json)
                .unwrap();
            let json: serde_json::Value = serde_json::from_str(&prepared.preview).unwrap();
            assert_eq!(json["records"].as_array().unwrap().len(), 1);
            assert_eq!(json["records"][0]["id"], 1);
            let selection = &json["export_metadata"]["selection"];
            if content.is_full() {
                assert_eq!(selection, &serde_json::to_value(&range).unwrap());
            } else {
                assert_eq!(selection, &serde_json::json!({"kind":"time_range"}));
                assert!(json["records"][0].get("start_time_ms").is_none());
            }
        }
    }

    #[test]
    fn command_summary_budget_counts_commands_without_copying_large_block_output() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut block: crate::block_view::BlockData = serde_json::from_value(serde_json::json!({
            "id": 23, "prompt": "private-prompt", "cmd": "cargo test", "cmd_markup": "private-markup",
            "output": "", "exit_code": 1, "estimated_height": 20, "line_count": 1,
            "cwd": "/private-directory", "command_exact":true, "output_head_dropped":true
        })).unwrap();
        block.output = "x".repeat(super::MAX_EXPORT_BYTES);
        let blocks = RefCell::new(std::collections::VecDeque::from([block]));
        let capture = |content| {
            SessionExportSnapshot::capture_selected(
                &BackendRecords::Blocks(blocks.borrow()),
                &ExportSelection::Failed,
                Some(content),
            )
        };
        assert!(capture(ExportContent::Full).is_err());
        let snapshot = capture(ExportContent::CommandSummary).unwrap();
        assert!(matches!(
            snapshot.0.as_slice(),
            [super::OwnedRecord::Summary(_)]
        ));
        let prepared = snapshot
            .prepare(ExportPrivacy::Original, SessionExportFormat::Json)
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&prepared.preview).unwrap();
        assert_eq!(
            json["records"][0],
            serde_json::json!({
                "id": 23, "cmd":"cargo test", "exit_code":1, "is_background":false,
                "command_exact":true, "command_truncated":false
            })
        );
        assert_eq!(json["export_metadata"]["truncated_output_records"], 0);
        let output = std::mem::take(&mut blocks.borrow_mut()[0].output);
        blocks.borrow_mut()[0].cmd = "TOKEN=fixture-command".into();
        let full = capture(ExportContent::Full)
            .unwrap()
            .prepare(ExportPrivacy::Redacted, SessionExportFormat::Json)
            .unwrap();
        let redacted: serde_json::Value = serde_json::from_str(&full.preview).unwrap();
        assert_eq!(redacted["records"][0]["command_exact"], false);
        assert!(blocks.borrow()[0].command_exact);
        blocks.borrow_mut()[0].cmd = output;
        assert!(capture(ExportContent::CommandSummary).is_err());
    }

    #[test]
    fn large_summary_selection_leaves_room_to_review_commands() {
        use super::{ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let ids: Vec<_> = (0..super::MAX_EXPORT_RECORDS as u64)
            .map(|i| u64::MAX - i)
            .collect();
        let mut store = UnifiedZoneStore::new();
        store
            .records
            .extend(ids.iter().copied().map(metadata_record));
        let store = RefCell::new(store);
        let selection = ExportSelection::Ids { ids };
        let records = BackendRecords::Metadata(store.borrow());
        for format in [SessionExportFormat::Json, SessionExportFormat::Markdown] {
            let prepared = SessionExportSnapshot::capture_selected(
                &records,
                &selection,
                Some(ExportContent::CommandSummary),
            )
            .unwrap()
            .prepare(ExportPrivacy::Redacted, format)
            .unwrap();
            assert!(prepared.preview.contains("cargo test"));
            assert!(prepared.preview.contains("PREVIEW TRUNCATED"));
            assert!(prepared.clipboard_text().is_err());
            let mut saved = Vec::new();
            prepared
                .snapshot
                .write(&mut saved, format, &super::AtomicUsize::new(0))
                .unwrap();
            if format == SessionExportFormat::Json {
                let json: serde_json::Value = serde_json::from_slice(&saved).unwrap();
                assert_eq!(
                    json["export_metadata"]["selection"],
                    serde_json::json!({
                        "kind":"ids", "count":super::MAX_EXPORT_RECORDS
                    })
                );
                assert_eq!(
                    json["records"].as_array().unwrap().len(),
                    super::MAX_EXPORT_RECORDS
                );
                assert_eq!(json["records"][0]["id"], u64::MAX);
            }
        }
    }

    #[test]
    fn copy_accepts_only_complete_redacted_documents_through_the_exact_byte_limit() {
        use super::{
            ExportContent, ExportPrivacy, ExportSelection, SessionExportSnapshot, PREVIEW_LIMIT,
        };
        let prepare = |cmd: &str, privacy, format| {
            let mut store = UnifiedZoneStore::new();
            let mut record = metadata_record(10);
            record.cmd = cmd.into();
            store.records.push_back(record);
            let store = RefCell::new(store);
            let records = BackendRecords::Metadata(store.borrow());
            SessionExportSnapshot::capture_selected(
                &records,
                &ExportSelection::All,
                Some(ExportContent::CommandSummary),
            )
            .unwrap()
            .prepare(privacy, format)
            .unwrap()
        };
        let redacted = ExportPrivacy::Redacted;
        for format in [SessionExportFormat::Markdown, SessionExportFormat::Json] {
            let base = prepare("x", redacted, format);
            let mut cmd = "x".repeat(PREVIEW_LIMIT + 1 - base.preview.len());
            let exact = prepare(&cmd, redacted, format);
            assert_eq!(exact.clipboard_text().unwrap().len(), PREVIEW_LIMIT);
            cmd.push('x');
            assert!(prepare(&cmd, redacted, format).clipboard_text().is_err());
            let inert = prepare("echo [PREVIEW TRUNCATED]", redacted, format);
            assert!(inert
                .clipboard_text()
                .unwrap()
                .contains("[PREVIEW TRUNCATED]"));
            let url = "curl https://alice:sample@host/a";
            let clean = prepare(url, redacted, format);
            assert!(!clean.clipboard_text().unwrap().contains("alice"));
            let original = prepare(url, ExportPrivacy::Original, format);
            assert!(original.preview.contains(url));
            assert!(original.clipboard_text().is_err());
        }
        let nul = prepare("a\0b", redacted, SessionExportFormat::Markdown);
        assert!(nul.display_text().contains("a␀b"));
        assert!(nul.clipboard_text().is_err());
        let json = prepare("a\0b", redacted, SessionExportFormat::Json);
        assert!(json.clipboard_text().unwrap().contains(r"a\u0000b"));
    }

    #[test]
    fn preview_cap_is_explicit_and_saved_output_stays_complete() {
        use super::{ExportPrivacy, ExportSelection, SessionExportSnapshot};
        let mut store = UnifiedZoneStore::new();
        let mut record = metadata_record(1);
        record.cmd = "界".repeat(40_000);
        store.records.push_back(record);
        let store = RefCell::new(store);
        let snapshot = SessionExportSnapshot::capture_selected(
            &BackendRecords::Metadata(store.borrow()),
            &ExportSelection::All,
            Some(super::ExportContent::Full),
        )
        .unwrap();
        let prepared = snapshot
            .prepare(ExportPrivacy::Original, SessionExportFormat::Json)
            .unwrap();
        assert!(prepared.preview.contains("[PREVIEW TRUNCATED"));
        assert!(prepared.preview.len() < 66_000);
        let mut bytes = Vec::new();
        prepared
            .snapshot
            .write(
                &mut bytes,
                SessionExportFormat::Json,
                &super::AtomicUsize::new(0),
            )
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            json["records"][0]["cmd"].as_str().unwrap().chars().count(),
            40_000
        );
        assert_eq!(json["export_metadata"]["unavailable_output_records"], 1);
    }

    fn assert_snapshot_parity(records: &BackendRecords<'_>) {
        let snapshot = super::SessionExportSnapshot::capture(records).unwrap();
        let mut json = Vec::new();
        snapshot
            .write(
                &mut json,
                SessionExportFormat::Json,
                &super::AtomicUsize::new(0),
            )
            .unwrap();
        assert_eq!(json, records_json(records).as_bytes());
        let mut expected = format!(
            "# Terminal Session Export\n\nTotal blocks: {}\n\n---\n\n",
            records.len()
        );
        for (i, record) in records.iter().enumerate() {
            expected.push_str(&format!("## Block #{}\n\n", i + 1));
            expected.push_str(&super::record_markdown(record));
            expected.push_str("\n---\n\n");
        }
        let mut markdown = Vec::new();
        snapshot
            .write(
                &mut markdown,
                SessionExportFormat::Markdown,
                &super::AtomicUsize::new(0),
            )
            .unwrap();
        assert_eq!(markdown, expected.as_bytes());
    }

    #[test]
    fn snapshot_stream_preserves_exact_json_and_markdown_bytes() {
        let blocks = RefCell::new(std::collections::VecDeque::new());
        assert_snapshot_parity(&BackendRecords::Blocks(blocks.borrow()));
        let block: crate::block_view::BlockData = serde_json::from_value(serde_json::json!({
            "id": 1, "prompt": "user 中文", "cmd": "printf '```'", "cmd_markup": "<b>cmd</b>",
            "output": "```\noutput 🦀", "exit_code": 1, "estimated_height": 20, "line_count": 2,
            "cwd": "/tmp/![host](example.invalid)", "start_time_ms": 10, "end_time_ms": 20,
            "duration_ms": 10
        }))
        .unwrap();
        blocks.borrow_mut().push_back(block);
        assert_snapshot_parity(&BackendRecords::Blocks(blocks.borrow()));
        let mut store = UnifiedZoneStore::new();
        assert_snapshot_parity(&BackendRecords::Metadata(RefCell::new(store).borrow()));
        store = UnifiedZoneStore::new();
        store.records.push_back(metadata_record(1));
        let mut degraded = metadata_record(2);
        degraded.completion_provenance = crate::block_view::CompletionProvenance::BoundaryInferred;
        store.records.push_back(degraded);
        store.insert_snapshot(
            1,
            ZoneOutputSnapshot {
                plain: "```\nretained 中文".into(),
                truncated: true,
            },
        );
        let store = RefCell::new(store);
        assert_snapshot_parity(&BackendRecords::Metadata(store.borrow()));
        // Capture remains independent of later live-store mutation/session changes.
        let snapshot =
            super::SessionExportSnapshot::capture(&BackendRecords::Metadata(store.borrow()))
                .unwrap();
        let before = records_json(&BackendRecords::Metadata(store.borrow()));
        store.borrow_mut().records.clear();
        let mut bytes = Vec::new();
        snapshot
            .write(
                &mut bytes,
                SessionExportFormat::Json,
                &super::AtomicUsize::new(0),
            )
            .unwrap();
        assert_eq!(bytes, before.as_bytes());
    }

    #[test]
    fn snapshot_budget_rejects_before_cloning_without_truncating() {
        let mut store = UnifiedZoneStore::new();
        let mut record = metadata_record(1);
        record.cmd = "x".repeat(super::MAX_EXPORT_BYTES);
        store.records.push_back(record);
        let store = RefCell::new(store);
        assert!(
            super::SessionExportSnapshot::capture(&BackendRecords::Metadata(store.borrow()))
                .is_err()
        );
        store.borrow_mut().records.clear();
        for id in 0..=super::MAX_EXPORT_RECORDS {
            store
                .borrow_mut()
                .records
                .push_back(metadata_record(id as u64));
        }
        assert!(
            super::SessionExportSnapshot::capture(&BackendRecords::Metadata(store.borrow()))
                .is_err()
        );
    }

    #[test]
    fn export_file_names_disambiguate_same_second_collisions() {
        assert_eq!(
            export_file_name(
                "20260725-101112",
                SessionExportFormat::Markdown.extension(),
                0
            ),
            "session-20260725-101112.md"
        );
        assert_eq!(
            export_file_name("20260725-101112", SessionExportFormat::Json.extension(), 2),
            "session-20260725-101112-2.json"
        );
    }

    fn metadata_record(id: u64) -> CompletedCommandRecord {
        CompletedCommandRecord {
            id,
            cmd: "cargo test".to_string(),
            exit_code: Some(1),
            start_time_ms: Some(10),
            end_time_ms: Some(25),
            duration_ms: Some(15),
            cwd: Some("/work".to_string()),
            is_background: false,
            completion_provenance: crate::block_view::CompletionProvenance::ShellReported,
            command_source: crate::block_view::CommandTextSource::ShellReported,
            start_mark_seen: true,
        }
    }

    /// A record with no retained snapshot must never export an empty output:
    /// the key is absent and `output_available` says so.
    #[test]
    fn unified_metadata_export_marks_output_unavailable_instead_of_empty() {
        let record = metadata_record(7);
        let json = serde_json::to_value(metadata_record_export(&record, None)).unwrap();
        assert_eq!(json["output_available"], false);
        assert!(json.get("output").is_none());
        assert!(json.get("output_truncated").is_none());
        assert_eq!(json["cmd"], "cargo test");

        let markdown = metadata_record_markdown(&record, None);
        assert!(markdown.contains("retained on the live Unified terminal surface only"));
        assert!(markdown.contains("**Exit Code:** 1"));
    }

    #[test]
    fn inferred_completion_exports_degraded_without_fabricated_timing() {
        let mut record = metadata_record(12);
        record.exit_code = None;
        record.completion_provenance = crate::block_view::CompletionProvenance::BoundaryInferred;
        // Even a hand-edited/older persistence record cannot smuggle timing
        // back onto a source which did not report its completion boundary.
        record.end_time_ms = Some(25);
        record.duration_ms = Some(15);
        let export = serde_json::to_value(metadata_record_export(&record, None)).unwrap();
        assert_eq!(export["completion_provenance"], "boundary_inferred");
        assert_eq!(export["lifecycle_health"], "degraded");
        assert_eq!(export["end_time_ms"], serde_json::Value::Null);
        assert_eq!(export["duration_ms"], serde_json::Value::Null);
        let markdown = metadata_record_markdown(&record, None);
        assert!(markdown.contains("**Lifecycle:** degraded (boundary_inferred)"));
        assert!(!markdown.contains("**Duration:**"));
    }

    #[test]
    fn unified_metadata_export_carries_a_retained_snapshot_and_its_truncation() {
        let record = metadata_record(8);
        let snapshot = ZoneOutputSnapshot {
            plain: "running 3 tests\ntest result: ok".to_string(),
            truncated: false,
        };
        let json = serde_json::to_value(metadata_record_export(&record, Some(&snapshot))).unwrap();
        assert_eq!(json["output"], "running 3 tests\ntest result: ok");
        assert_eq!(json["output_truncated"], false);
        assert_eq!(json["output_available"], true);
        assert!(metadata_record_markdown(&record, Some(&snapshot))
            .contains("**Output:**\n```\nrunning 3 tests\ntest result: ok\n```\n\n"));

        let truncated = ZoneOutputSnapshot {
            plain: "…last lines".to_string(),
            truncated: true,
        };
        let json = serde_json::to_value(metadata_record_export(&record, Some(&truncated))).unwrap();
        assert_eq!(json["output_truncated"], true);
        assert!(metadata_record_markdown(&record, Some(&truncated))
            .contains("**Output:** (truncated to the last 64 KiB)\n```\n…last lines\n```\n\n"));
    }

    /// Snapshot text is untrusted command output: a fence it could close would
    /// let it escape its own block and forge document structure.
    #[test]
    fn snapshot_markdown_fence_outlives_backticks_in_the_output() {
        let mut record = metadata_record(9);
        record.cmd = "printf '```'".to_string();
        let snapshot = ZoneOutputSnapshot {
            plain: "```\n## not a document heading".to_string(),
            truncated: false,
        };
        let markdown = metadata_record_markdown(&record, Some(&snapshot));
        assert!(markdown.contains("**Command:**\n````bash\nprintf '```'\n````\n\n"));
        assert!(markdown.contains("**Output:**\n````\n```\n## not a document heading\n````\n\n"));
    }

    #[test]
    fn metadata_markdown_keeps_directory_syntax_inside_a_code_fence() {
        for cwd in [
            "/work/![image](https://example.invalid/pixel)",
            "/work/<img src='https://example.invalid/pixel'>",
            "/work/```\n## fabricated heading",
            "/work/中文 🦀",
        ] {
            let mut record = metadata_record(13);
            record.cwd = Some(cwd.to_string());
            let markdown = metadata_record_markdown(&record, None);
            let fence = markdown_fence(cwd);
            assert!(
                markdown.ends_with(&format!("**Directory:**\n{fence}\n{cwd}\n{fence}\n\n")),
                "{markdown}"
            );
            let json = serde_json::to_value(metadata_record_export(&record, None)).unwrap();
            assert_eq!(json["cwd"], cwd);
        }
    }

    /// Budget eviction removes only snapshot bytes; the surviving record must
    /// export exactly like one that never had output retained.
    #[test]
    fn budget_evicted_snapshot_exports_as_unavailable_again() {
        let mut store = UnifiedZoneStore::new();
        store.records.push_back(metadata_record(90));
        store.insert_snapshot(
            90,
            ZoneOutputSnapshot {
                plain: "compiling".to_string(),
                truncated: false,
            },
        );

        let retained = RefCell::new(store);
        let value: serde_json::Value =
            serde_json::from_str(&records_json(&BackendRecords::Metadata(retained.borrow())))
                .expect("valid metadata export JSON");
        assert_eq!(value[0]["output"], "compiling");

        retained.borrow_mut().enforce_snapshot_budget(0);
        let value: serde_json::Value =
            serde_json::from_str(&records_json(&BackendRecords::Metadata(retained.borrow())))
                .expect("valid metadata export JSON");
        let object = value[0].as_object().expect("one exported record");
        assert_eq!(object.get("cmd"), Some(&serde_json::json!("cargo test")));
        assert_eq!(
            object.get("output_available"),
            Some(&serde_json::json!(false))
        );
        assert!(!object.contains_key("output"));
        assert!(!object.contains_key("output_truncated"));
    }
}
