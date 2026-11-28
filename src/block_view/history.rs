//! Persist structured block history as length-prefixed rkyv records.
//!
//! The in-memory deque is already bounded and seeded from this file, so saves
//! replace the file rather than append duplicate records.

use super::zone_history;
use super::{mutate_block_data_and_redraw, BlockData, BlockFinishedCallback, TermView};
use crate::persistence::{self, PersistenceKey};
use gtk::{glib, prelude::*};
use jterm_core::screen_replay::FinishedHistoryFrame;
use jterm_gtk_view::HistoryCheckpoint;
use relm4::gtk;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_ENCODED_RECORD_BYTES: usize = 16 * 1024 * 1024;
const MAX_DECODED_RECORD_BYTES: usize = 16 * 1024 * 1024;
const HISTORY_ZSTD_WINDOW_LOG_MAX: u32 = 24;
const MAX_HISTORY_FILE_BYTES: usize = 256 * 1024 * 1024;
const MAX_HISTORY_DECODED_BYTES: usize = 256 * 1024 * 1024;
const MAX_HISTORY_FRAMES: usize = 100_000;
const MAX_HISTORY_DECODE_DURATION: Duration = Duration::from_secs(5);
const HISTORY_LOCK_TIMEOUT: Duration = Duration::from_millis(500);
const HISTORY_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(5);
/// One decode can briefly own the 16 MiB encoded frame, a 16 MiB decompressed
/// archive, and the newly deserialized owned strings before either input Vec is
/// released. Reserve another 16 MiB for zstd/allocator scratch; the retained
/// result permit may legitimately be zero and cannot cover this peak.
const HISTORY_LOAD_TRANSIENT_ESTIMATED_BYTES: usize = 64 * 1024 * 1024;
const CLEAR_TOMBSTONE_MAGIC: &[u8] = b"ANVIL-BLOCK-HISTORY-CLEAR-V1\0";
const CLEAR_TOMBSTONE_FRAME_BYTES: usize = 4 + CLEAR_TOMBSTONE_MAGIC.len() + 16;

/// Persistence-worker / failure-surface label for a Block-history save.
///
/// Named rather than inline so the window can route this one operation to a
/// sticky Retry bar instead of the ordinary toast cooldown: its failures are
/// fail-closed states that stay stuck until somebody acts. Forge and anvil
/// both enqueue under this same string so `drain_failures` →
/// `persistence_failure_surface` can raise the bar for worker I/O refusals.
pub(crate) const BLOCK_HISTORY_PERSIST_OPERATION: &str = "Save Block history";

/// What answering the Block-history failure bar has to do for one pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryRetryAction {
    /// The load failed, so the save is refusing on purpose. Saving again would
    /// refuse again — and must, or an unreadable file would become a licence to
    /// overwrite whatever is really on disk. Restart the load; the ordinary
    /// save path resumes from its result.
    ReloadFirst,
    /// A full volume, a permission change, a lock that never cleared, a
    /// revision that moved: a save that can simply be attempted again.
    SaveAgain,
}

/// Observation of this pane's last Block-history load attempt.
///
/// Forge keeps a richer async `Loaded(Arc<LoadedHistory>)` payload for the
/// persistence worker. Anvil's load is still synchronous on the GTK thread, so
/// `Loaded` is a unit marker — Retry and refuse-to-overwrite only need to know
/// whether the load *Failed*. Saves enqueue under
/// [`BLOCK_HISTORY_PERSIST_OPERATION`] with the revision intent snapshotted
/// from this pane's baselines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum HistoryLoadOutcome {
    #[default]
    Idle,
    Pending,
    Loaded,
    Failed {
        kind: io::ErrorKind,
        message: Arc<str>,
    },
}

pub(crate) fn history_retry_action(outcome: &HistoryLoadOutcome) -> HistoryRetryAction {
    match outcome {
        HistoryLoadOutcome::Failed { .. } => HistoryRetryAction::ReloadFirst,
        HistoryLoadOutcome::Idle | HistoryLoadOutcome::Pending | HistoryLoadOutcome::Loaded => {
            HistoryRetryAction::SaveAgain
        }
    }
}

/// Ordinary saves must not replace an unreadable Block-history file.
fn refuse_save_for_failed_load(outcome: &HistoryLoadOutcome) -> Option<io::Error> {
    match outcome {
        HistoryLoadOutcome::Failed { kind, message } => Some(io::Error::new(
            *kind,
            format!("refusing to overwrite Block history that failed to load: {message}"),
        )),
        HistoryLoadOutcome::Idle | HistoryLoadOutcome::Pending | HistoryLoadOutcome::Loaded => None,
    }
}

fn encode_clear_tombstone(token: u128) -> Vec<u8> {
    let mut frame = Vec::with_capacity(CLEAR_TOMBSTONE_MAGIC.len() + 16);
    frame.extend_from_slice(CLEAR_TOMBSTONE_MAGIC);
    frame.extend_from_slice(&token.to_le_bytes());
    frame
}

fn decode_clear_tombstone(frame: &[u8]) -> Option<u128> {
    let token = frame.strip_prefix(CLEAR_TOMBSTONE_MAGIC)?;
    let token: [u8; 16] = token.try_into().ok()?;
    Some(u128::from_le_bytes(token))
}

fn new_clear_tombstone() -> u128 {
    (u128::from(next_temp_id()) << 64) | u128::from(next_temp_id())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryRevision {
    Missing,
    Present {
        device: u64,
        inode: u64,
        len: u64,
        modified_seconds: i64,
        modified_nanoseconds: i64,
    },
}

impl HistoryRevision {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self::Present {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
        }
    }
}

/// Fully resolved persistence target. Explicit Clear authority is bound to
/// both fields so a later config reload cannot silently redirect deletion to a
/// different file or rewrite the original target with a different codec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HistoryTarget {
    path: PathBuf,
    compress: bool,
}

/// Per-pane observation of one resolved history path. This value moves with
/// `TermView`; unlike the former pointer-keyed process-global maps, allocator
/// address reuse can neither inherit nor erase another pane's authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HistoryBaseline {
    revision: Option<HistoryRevision>,
    clear_tombstone: Option<u128>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PlannedHistorySave {
    target: HistoryTarget,
    explicit_replace: bool,
}

pub(crate) struct PaneHistoryInit {
    pub(crate) id: Uuid,
    pub(super) handoff: Option<BlockHistoryHandoff>,
}

impl PaneHistoryInit {
    pub(crate) fn new(saved: Option<Uuid>) -> Self {
        Self {
            id: saved.unwrap_or_else(Uuid::new_v4),
            handoff: None,
        }
    }
}

impl Default for PaneHistoryInit {
    fn default() -> Self {
        Self::new(None)
    }
}

pub(super) struct BlockHistoryHandoff {
    blocks: VecDeque<BlockData>,
    reserved_ids: HashSet<u64>,
    baselines: Arc<Mutex<HashMap<PathBuf, HistoryBaseline>>>,
    outcome: HistoryLoadOutcome,
    pending_clear: Arc<Mutex<VecDeque<HistoryTarget>>>,
}

fn scoped_history_path(base: &Path, owner: Uuid, extension: &str) -> Option<PathBuf> {
    // Keep the configured directory and bound the derived filename even when
    // the original basename is long or contains non-UTF-8 bytes.
    let namespace = glib::compute_checksum_for_data(
        glib::ChecksumType::Sha256,
        base.file_name()?.as_encoded_bytes(),
    )?;
    Some(base.with_file_name(format!(".anvil-history-{namespace}-{owner}.{extension}")))
}

fn configured_history_target(
    path: Option<&str>,
    compress: bool,
    owner: Uuid,
) -> Option<HistoryTarget> {
    Some(HistoryTarget {
        path: scoped_history_path(&history_path(path?), owner, "blocks")?,
        compress,
    })
}

fn baseline_observation(
    baselines: &HashMap<PathBuf, HistoryBaseline>,
    path: &Path,
) -> (Option<HistoryRevision>, Option<u128>) {
    baselines.get(path).map_or((None, None), |baseline| {
        (baseline.revision, baseline.clear_tombstone)
    })
}

fn replace_history_baseline(
    baselines: &Mutex<HashMap<PathBuf, HistoryBaseline>>,
    path: PathBuf,
    revision: Option<HistoryRevision>,
    clear_tombstone: Option<u128>,
) {
    baselines
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            path,
            HistoryBaseline {
                revision,
                clear_tombstone,
            },
        );
}

/// Armed Clears are always first and retain user order. Once all succeed, a
/// changed configured target is saved normally in the same call so new
/// post-switch work is not stranded. Exact targets already cleared are not
/// written twice.
fn plan_history_saves(
    pending: &VecDeque<HistoryTarget>,
    configured: Option<HistoryTarget>,
) -> Vec<PlannedHistorySave> {
    let mut saves = Vec::with_capacity(pending.len().saturating_add(1));
    for pending in pending {
        saves.push(PlannedHistorySave {
            target: pending.clone(),
            explicit_replace: true,
        });
    }
    if let Some(target) = configured.filter(|target| !pending.contains(target)) {
        saves.push(PlannedHistorySave {
            target,
            explicit_replace: false,
        });
    }
    saves
}

fn enqueue_pending_clear(pending: &Mutex<VecDeque<HistoryTarget>>, target: Option<HistoryTarget>) {
    let Some(target) = target else {
        return;
    };
    let mut pending = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !pending.contains(&target) {
        pending.push_back(target);
    }
}

fn consume_succeeded_pending(
    pending: &Mutex<VecDeque<HistoryTarget>>,
    succeeded: &HistoryTarget,
) -> bool {
    let mut pending = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if pending.front() == Some(succeeded) {
        pending.pop_front();
        true
    } else {
        false
    }
}

/// Conservative retained-byte charge for a Block-history snapshot handed to the
/// persistence worker. Capacities (not lengths) so admission never undercounts
/// memory the closure already owns.
fn estimated_snapshot_retained_bytes(blocks: &[BlockData], capacity: usize) -> usize {
    let inline = capacity.saturating_mul(std::mem::size_of::<BlockData>());
    blocks.iter().fold(
        std::mem::size_of::<Vec<BlockData>>().saturating_add(inline),
        |total, block| {
            total
                .saturating_add(block.prompt.capacity())
                .saturating_add(block.cmd.capacity())
                .saturating_add(block.cmd_markup.as_ref().map_or(0, String::capacity))
                .saturating_add(block.output.capacity())
                .saturating_add(block.finished_document_bytes())
                .saturating_add(block.cwd.as_ref().map_or(0, String::capacity))
        },
    )
}

fn replace_reserved_history_ids(reserved: &RefCell<HashSet<u64>>, seen_ids: HashSet<u64>) {
    // The scanner admits at most one decoded id per bounded history frame.
    debug_assert!(seen_ids.len() <= MAX_HISTORY_FRAMES);
    *reserved.borrow_mut() = seen_ids;
}

/// Expand only the shell-style `~/` prefix used in configuration.
fn expand_home_prefix_with(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

fn history_path(path: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    expand_home_prefix_with(path, home.as_deref())
}

fn legacy_zone_path(base: &Path) -> Option<PathBuf> {
    // This reproduces the names written by the shared-zone history codec.
    let mut name = base.file_stem()?.to_os_string();
    name.push("-zones");
    if let Some(extension) = base.extension() {
        name.push(".");
        name.push(extension);
    }
    Some(base.with_file_name(name))
}

fn temp_file_name(target: &Path) -> io::Result<OsString> {
    let file_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("history path has no file name: {}", target.display()),
        )
    })?;
    let sequence = next_temp_id();
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(format!(".tmp-{}-{sequence}", std::process::id()));
    Ok(name)
}

fn next_temp_id() -> u64 {
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut random = [0_u8; std::mem::size_of::<u64>()];
    // SAFETY: random is a writable buffer of the exact supplied length;
    // nonblocking entropy failure falls through to a monotonic/time mix.
    let read = unsafe {
        nix::libc::getrandom(
            random.as_mut_ptr().cast(),
            random.len(),
            nix::libc::GRND_NONBLOCK,
        )
    };
    if read == random.len() as isize {
        return u64::from_ne_bytes(random) ^ sequence;
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    timestamp ^ sequence.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from(std::process::id())
}

fn lock_file_name(target: &Path) -> io::Result<OsString> {
    let file_name = target.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("history path has no file name: {}", target.display()),
        )
    })?;
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(".lock");
    Ok(name)
}

fn parent_path(target: &Path) -> &Path {
    target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Create missing private directories, then retain a no-follow descriptor for
/// the final parent. Existing shared parents (for example `/tmp`) are never
/// chmodded as a side effect of enabling history.
fn open_parent_directory(target: &Path) -> io::Result<File> {
    let parent = parent_path(target);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(parent)?;

    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(parent)?;
    let metadata = directory.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("history parent is not a directory: {}", parent.display()),
        ));
    }
    let mode = metadata.permissions().mode();
    if mode & 0o022 != 0 && mode & nix::libc::S_ISVTX == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "history parent is group/world writable without the sticky bit: {}",
                parent.display()
            ),
        ));
    }
    Ok(directory)
}

fn validate_regular_user_file(file: &File, path: &Path, label: &str) -> io::Result<fs::Metadata> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not a regular file: {}", path.display()),
        ));
    }
    // SAFETY: `geteuid` has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{label} is not owned by the current user: {}",
                path.display()
            ),
        ));
    }
    if metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{label} has multiple hard links: {}", path.display()),
        ));
    }
    Ok(metadata)
}

fn open_history_file(path: &Path) -> io::Result<Option<(File, fs::Metadata)>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = validate_regular_user_file(&file, path, "block history")?;
    if metadata.len() > MAX_HISTORY_FILE_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "block history is {} bytes, exceeding the {} byte limit: {}",
                metadata.len(),
                MAX_HISTORY_FILE_BYTES,
                path.display()
            ),
        ));
    }
    Ok(Some((file, metadata)))
}

struct HistoryFileLock {
    directory: File,
    file: File,
}

fn lock_exclusive_bounded(file: &File, label: &str) -> io::Result<()> {
    let started = Instant::now();
    loop {
        // SAFETY: `file` owns a live descriptor for this call; flock retains no
        // pointer and the descriptor remains live for the guard's lifetime.
        let result =
            unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_EX | nix::libc::LOCK_NB) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            if started.elapsed() >= HISTORY_LOCK_TIMEOUT {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("timed out waiting for {label}"),
                ));
            }
            continue;
        }
        if error
            .raw_os_error()
            .is_some_and(|code| code == nix::libc::EAGAIN || code == nix::libc::EWOULDBLOCK)
        {
            let remaining = HISTORY_LOCK_TIMEOUT.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("timed out waiting for {label}"),
                ));
            }
            std::thread::sleep(HISTORY_LOCK_RETRY_INTERVAL.min(remaining));
            continue;
        }
        return Err(error);
    }
}

impl HistoryFileLock {
    fn acquire(target: &Path) -> io::Result<Self> {
        let parent_directory = open_parent_directory(target)?;
        // Lock the namespace before opening the named lock entry. A competing
        // process cannot bypass an existing guard merely by renaming that entry
        // and creating a new inode at the original pathname.
        lock_exclusive_bounded(&parent_directory, "block-history directory lock")?;
        let file = match (|| {
            let path = parent_path(target).join(lock_file_name(target)?);
            let file = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC)
                .open(&path)?;
            validate_regular_user_file(&file, &path, "block-history lock")?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            lock_exclusive_bounded(&file, "block-history file lock")?;
            Ok::<_, io::Error>(file)
        })() {
            Ok(file) => file,
            Err(error) => {
                // SAFETY: the descriptor remains live through this call.
                let _ =
                    unsafe { nix::libc::flock(parent_directory.as_raw_fd(), nix::libc::LOCK_UN) };
                return Err(error);
            }
        };
        Ok(Self {
            directory: parent_directory,
            file,
        })
    }
}

impl Drop for HistoryFileLock {
    fn drop(&mut self) {
        // Explicit unlock matters after `fork`: a child may inherit another
        // reference to this open-file description, but it must not extend this
        // logical critical section after the parent guard is dropped.
        // SAFETY: the descriptor is live until this method returns.
        if unsafe { nix::libc::flock(self.file.as_raw_fd(), nix::libc::LOCK_UN) } != 0 {
            log::warn!(
                "failed to unlock block-history file: {}",
                io::Error::last_os_error()
            );
        }
        // SAFETY: this descriptor is also live through the call.
        if unsafe { nix::libc::flock(self.directory.as_raw_fd(), nix::libc::LOCK_UN) } != 0 {
            log::warn!(
                "failed to unlock block-history directory: {}",
                io::Error::last_os_error()
            );
        }
    }
}

/// Write beside `target`, sync, then atomically rename over the previous file.
fn create_unique_temp(target: &Path) -> io::Result<(File, PathBuf)> {
    let parent = parent_path(target);
    for _ in 0..128 {
        let temp_path = parent.join(temp_file_name(target)?);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .open(&temp_path)
        {
            Ok(file) => return Ok((file, temp_path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique block-history temporary file",
    ))
}

pub(super) fn atomic_write(
    target: &Path,
    write_contents: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    atomic_write_checkpoints(target, write_contents, |_| Ok(()))
}

// The production path and crash tests share the actual filesystem operations.
// The no-op observer is optimized away in ordinary builds. Returning an error
// models a syscall failure at that boundary, without global/environment hooks.
fn atomic_write_checkpoints(
    target: &Path,
    write_contents: impl FnOnce(&mut File) -> io::Result<()>,
    mut checkpoint: impl FnMut(&'static str) -> io::Result<()>,
) -> io::Result<()> {
    let parent_directory = open_parent_directory(target)?;

    let (mut temp, temp_path) = create_unique_temp(target)?;
    let result = (|| {
        temp.set_permissions(fs::Permissions::from_mode(0o600))?;
        checkpoint("created")?;
        write_contents(&mut temp)?;
        checkpoint("written")?;
        temp.flush()?;
        checkpoint("flushed")?;
        temp.sync_all()?;
        checkpoint("synced")?;
        drop(temp);
        fs::rename(&temp_path, target)?;
        checkpoint("renamed")?;
        parent_directory.sync_all()?;
        checkpoint("durable")?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

#[cfg(test)]
fn push_bounded_back<T>(items: &mut VecDeque<T>, item: T, limit: usize) {
    if limit == 0 {
        return;
    }
    if items.len() == limit {
        items.pop_front();
    }
    items.push_back(item);
}

fn decode_record(data: &[u8], compressed: bool, max_decoded_bytes: usize) -> io::Result<Vec<u8>> {
    if !compressed {
        if data.len() > max_decoded_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("block history record exceeds {max_decoded_bytes} bytes"),
            ));
        }
        return Ok(data.to_vec());
    }

    let mut decoder =
        zstd::Decoder::new(data).map_err(|error| io::Error::other(error.to_string()))?;
    // The output cap does not bound zstd's internal history window. Match the
    // largest decoded record before a hostile frame can allocate its window.
    decoder.window_log_max(HISTORY_ZSTD_WINDOW_LOG_MAX)?;
    let mut decoded = Vec::new();
    decoder
        .take(max_decoded_bytes as u64 + 1)
        .read_to_end(&mut decoded)?;
    if decoded.len() > max_decoded_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("block history record expands beyond {max_decoded_bytes} bytes"),
        ));
    }
    Ok(decoded)
}

/// Exact BlockData archive used before `output_head_dropped` was persisted.
/// Records carry [`super::blocks::BLOCK_LIFECYCLE_SCHEMA_V3`].
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LegacyBlockDataV3 {
    id: u64,
    prompt: String,
    cmd: String,
    cmd_markup: Option<String>,
    output: String,
    exit_code: Option<i32>,
    lifecycle_schema: u32,
    completion_provenance: super::CompletionProvenanceWire,
    start_mark_seen: bool,
    estimated_height: i32,
    line_count: usize,
    start_time_ms: Option<u64>,
    end_time_ms: Option<u64>,
    duration_ms: Option<u64>,
    cwd: Option<String>,
    cols: u16,
    command_exact: bool,
    command_truncated: bool,
}

impl From<LegacyBlockDataV3> for BlockData {
    fn from(legacy: LegacyBlockDataV3) -> Self {
        Self {
            id: legacy.id,
            prompt: legacy.prompt,
            cmd: legacy.cmd,
            cmd_markup: legacy.cmd_markup,
            output: legacy.output,
            exit_code: legacy.exit_code,
            lifecycle_schema: super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: legacy.completion_provenance,
            start_mark_seen: legacy.start_mark_seen,
            estimated_height: legacy.estimated_height,
            line_count: legacy.line_count,
            start_time_ms: legacy.start_time_ms,
            end_time_ms: legacy.end_time_ms,
            duration_ms: legacy.duration_ms,
            cwd: legacy.cwd,
            cols: legacy.cols,
            command_exact: legacy.command_exact,
            command_truncated: legacy.command_truncated,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        }
    }
}

/// Exact BlockData archive used before completion provenance/start evidence
/// was added. rkyv validates field layout, so serde defaults cannot recover
/// these frames; an explicit fallback is required to preserve recent history.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct LegacyBlockDataV2 {
    id: u64,
    prompt: String,
    cmd: String,
    cmd_markup: Option<String>,
    output: String,
    exit_code: Option<i32>,
    estimated_height: i32,
    line_count: usize,
    start_time_ms: Option<u64>,
    end_time_ms: Option<u64>,
    duration_ms: Option<u64>,
    cwd: Option<String>,
    cols: u16,
}

impl From<LegacyBlockDataV2> for BlockData {
    fn from(legacy: LegacyBlockDataV2) -> Self {
        let is_background = legacy.cmd.trim().is_empty();
        let trusted_completion = !is_background && legacy.exit_code.is_some();
        Self {
            id: legacy.id,
            prompt: legacy.prompt,
            cmd: legacy.cmd,
            cmd_markup: legacy.cmd_markup,
            output: legacy.output,
            exit_code: (!is_background).then_some(legacy.exit_code).flatten(),
            lifecycle_schema: super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: (if trusted_completion {
                super::CompletionProvenance::JournalRecovered
            } else {
                super::CompletionProvenance::Unknown
            })
            .into(),
            start_mark_seen: trusted_completion,
            estimated_height: legacy.estimated_height,
            line_count: legacy.line_count,
            start_time_ms: trusted_completion.then_some(legacy.start_time_ms).flatten(),
            end_time_ms: trusted_completion.then_some(legacy.end_time_ms).flatten(),
            duration_ms: trusted_completion.then_some(legacy.duration_ms).flatten(),
            cwd: legacy.cwd,
            cols: legacy.cols,
            // Legacy snapshots predate command-text provenance: fail closed.
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        }
    }
}

fn decode_rkyv_body(data: &[u8]) -> Option<BlockData> {
    rkyv::from_bytes::<BlockData, rkyv::rancor::Error>(data)
        .ok()
        .filter(|block| block.lifecycle_schema == super::blocks::BLOCK_LIFECYCLE_SCHEMA)
        .or_else(|| {
            rkyv::from_bytes::<LegacyBlockDataV3, rkyv::rancor::Error>(data)
                .ok()
                .filter(|block| block.lifecycle_schema == super::blocks::BLOCK_LIFECYCLE_SCHEMA_V3)
                .map(BlockData::from)
        })
        .or_else(|| {
            rkyv::from_bytes::<LegacyBlockDataV2, rkyv::rancor::Error>(data)
                .ok()
                .map(BlockData::from)
        })
        .map(normalize_block_lifecycle)
}

fn decode_rkyv_block(data: &[u8]) -> Option<BlockData> {
    let frame = FinishedHistoryFrame::read(data);
    if let Some(mut block) = decode_rkyv_body(frame.record) {
        block.finished_document = frame.document(&block.output).map(Arc::new);
        block.output_source = match block.finished_document.as_deref() {
            Some(document) => document.output_source(),
            None => frame.output_source(),
        };
        Some(block)
    } else if frame.record.len() != data.len() {
        decode_rkyv_body(data)
    } else {
        None
    }
}

fn attach_finished_document<'a>(block: &BlockData, body: &'a [u8]) -> Cow<'a, [u8]> {
    if let Some(document) = block.finished_document.as_deref() {
        let frame = document.attach(&block.output, body);
        if matches!(frame, Cow::Owned(_)) {
            return frame;
        }
    }
    block
        .output_source
        .as_ref()
        .map_or(Cow::Borrowed(body), |source| {
            FinishedHistoryFrame::attach_source(source, body)
        })
}

fn decode_block_record(data: &[u8], prefer_compressed: bool) -> io::Result<(BlockData, usize)> {
    let decode_as = |compressed| -> io::Result<(BlockData, usize)> {
        let decoded = decode_record(data, compressed, MAX_DECODED_RECORD_BYTES)?;
        let decoded_len = decoded.len();
        let block = decode_rkyv_block(&decoded).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Block-history rkyv record",
            )
        })?;
        Ok((block, decoded_len))
    };

    decode_as(prefer_compressed)
        .or_else(|_| decode_as(!prefer_compressed))
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "block-history frame is neither a valid raw nor bounded zstd BlockData record",
            )
        })
}

fn normalize_block_lifecycle(mut block: BlockData) -> BlockData {
    if block.is_background() {
        block.exit_code = None;
        block.completion_provenance = super::CompletionProvenance::Unknown.into();
        block.start_mark_seen = false;
    }
    if block.is_background() || !block.timing_is_authoritative() {
        block.start_time_ms = None;
        block.end_time_ms = None;
        block.duration_ms = None;
    }
    block
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UndecodablePolicy {
    Skip,
    Reject,
}

struct LoadedRecords {
    blocks: VecDeque<BlockData>,
    total_loaded: usize,
    revision: HistoryRevision,
    fully_decoded: bool,
    fully_retained: bool,
    /// Estimated bytes held by `blocks`, matching the loader's retained-byte
    /// accounting. The restore path charges exactly this against the
    /// persistence byte budget.
    retained_estimated_bytes: usize,
    /// Every successfully decoded id in the bounded scan, including records
    /// omitted from the resident tail. Returned to the UI loader without any
    /// process-global side effect; strict save rereads simply discard it.
    seen_ids: Option<HashSet<u64>>,
    clear_tombstone: Option<u128>,
}

/// Read one four-byte frame header while preserving the distinction between a
/// clean frame-boundary EOF, a corrupt partial header, and a real I/O failure.
fn read_frame_header(file: &mut File, frame_index: usize) -> io::Result<Option<[u8; 4]>> {
    let mut header = [0u8; 4];
    let mut read = 0usize;
    while read < header.len() {
        match file.read(&mut header[read..]) {
            Ok(0) if read == 0 => return Ok(None),
            Ok(0) => {
                log::warn!(
                    "load_history: partial header for frame #{frame_index} ({read}/4 bytes)"
                );
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("partial block-history frame header #{frame_index}: {read}/4 bytes"),
                ));
            }
            Ok(count) => read += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                log::warn!("load_history: I/O error reading frame #{frame_index} header: {error}");
                return Err(error);
            }
        }
    }
    Ok(Some(header))
}

fn read_frame_payload(file: &mut File, payload: &mut [u8], frame_index: usize) -> io::Result<()> {
    let mut read = 0usize;
    while read < payload.len() {
        match file.read(&mut payload[read..]) {
            Ok(0) => {
                log::warn!(
                    "load_history: partial payload for frame #{frame_index} ({read}/{} bytes)",
                    payload.len()
                );
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "partial block-history frame payload #{frame_index}: {read}/{} bytes",
                        payload.len()
                    ),
                ));
            }
            Ok(count) => read += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                log::warn!("load_history: I/O error reading frame #{frame_index} payload: {error}");
                return Err(error);
            }
        }
    }
    Ok(())
}

fn read_history_records(
    path: &Path,
    prefer_compressed: bool,
    keep_limit: usize,
    undecodable_policy: UndecodablePolicy,
) -> io::Result<LoadedRecords> {
    read_history_records_with_options(
        path,
        prefer_compressed,
        keep_limit,
        undecodable_policy,
        None,
        false,
    )
}

fn read_history_records_with_retained_budget(
    path: &Path,
    prefer_compressed: bool,
    keep_limit: usize,
    undecodable_policy: UndecodablePolicy,
    retained_byte_limit: Option<usize>,
) -> io::Result<LoadedRecords> {
    read_history_records_with_options(
        path,
        prefer_compressed,
        keep_limit,
        undecodable_policy,
        retained_byte_limit,
        true,
    )
}

/// Reserve decoder working memory first, then take only the currently
/// available result budget. No permit waits: a queued weighted save may own
/// the missing capacity and is itself waiting for this single worker. The
/// returned reservation holds the exact retained charge; keep it alive until
/// the decoded blocks are installed.
fn read_history_records_reserved(
    path: &Path,
    prefer_compressed: bool,
    load_limit: usize,
) -> io::Result<(LoadedRecords, persistence::EstimatedBytesReservation)> {
    let _transient =
        persistence::try_reserve_estimated_bytes(HISTORY_LOAD_TRANSIENT_ESTIMATED_BYTES)?;
    let mut reservation =
        persistence::reserve_estimated_bytes_up_to(super::MAX_COMPLETED_BLOCK_RETAINED_BYTES)?;
    let retained_budget = reservation.estimated_bytes();
    let loaded = read_history_records_with_retained_budget(
        path,
        prefer_compressed,
        load_limit,
        UndecodablePolicy::Skip,
        Some(retained_budget),
    )?;
    debug_assert!(loaded.retained_estimated_bytes <= retained_budget);
    reservation.shrink_to(loaded.retained_estimated_bytes);
    Ok((loaded, reservation))
}

fn read_history_records_with_options(
    path: &Path,
    prefer_compressed: bool,
    keep_limit: usize,
    undecodable_policy: UndecodablePolicy,
    retained_byte_limit: Option<usize>,
    collect_seen_ids: bool,
) -> io::Result<LoadedRecords> {
    let Some((mut file, metadata)) = open_history_file(path)? else {
        return Ok(LoadedRecords {
            blocks: VecDeque::new(),
            total_loaded: 0,
            revision: HistoryRevision::Missing,
            fully_decoded: true,
            fully_retained: true,
            retained_estimated_bytes: 0,
            seen_ids: collect_seen_ids.then(HashSet::new),
            clear_tombstone: None,
        });
    };
    let revision = HistoryRevision::from_metadata(&metadata);

    let mut blocks: VecDeque<BlockData> = VecDeque::new();
    let mut retained_costs: VecDeque<usize> = VecDeque::new();
    let mut retained_estimated_bytes = 0usize;
    let mut retained_records_dropped = false;
    let mut total_loaded = 0usize;
    let mut total_file_bytes = 0usize;
    let mut total_decoded_bytes = 0usize;
    let mut undecodable = 0usize;
    let mut frame_index = 0usize;
    let mut seen_ids = collect_seen_ids.then(HashSet::new);
    let mut duplicate_ids = 0usize;
    let mut clear_tombstone = None;
    let decode_started = Instant::now();
    loop {
        validate_history_progress(frame_index, decode_started.elapsed(), false)?;
        let Some(header) = read_frame_header(&mut file, frame_index)? else {
            break;
        };
        validate_history_progress(frame_index, decode_started.elapsed(), true)?;
        total_file_bytes = total_file_bytes.checked_add(header.len()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::FileTooLarge, "block-history size overflow")
        })?;
        let len = u32::from_le_bytes(header) as usize;
        if len > MAX_ENCODED_RECORD_BYTES {
            log::warn!(
                "load_history: frame #{frame_index} length {len} exceeds the {MAX_ENCODED_RECORD_BYTES} byte limit"
            );
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("oversized block-history frame #{frame_index}: {len} bytes"),
            ));
        }
        total_file_bytes = total_file_bytes.checked_add(len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::FileTooLarge, "block-history size overflow")
        })?;
        if total_file_bytes > MAX_HISTORY_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("block history exceeds {MAX_HISTORY_FILE_BYTES} bytes while reading"),
            ));
        }

        let mut payload = vec![0u8; len];
        read_frame_payload(&mut file, &mut payload, frame_index)?;
        if let Some(token) = decode_clear_tombstone(&payload) {
            // A tombstone is an atomic persisted clear barrier. Any frames
            // before it are logically obsolete (writers normally place it
            // first, but this ordering rule also makes recovery deterministic).
            clear_tombstone = Some(token);
            blocks.clear();
            retained_costs.clear();
            retained_estimated_bytes = 0;
            total_loaded = 0;
            retained_records_dropped = false;
            if let Some(seen_ids) = seen_ids.as_mut() {
                seen_ids.clear();
            }
            duplicate_ids = 0;
            frame_index = frame_index.saturating_add(1);
            continue;
        }
        match decode_block_record(&payload, prefer_compressed) {
            Ok((block, decoded_len)) => {
                total_decoded_bytes =
                    total_decoded_bytes
                        .checked_add(decoded_len)
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::FileTooLarge,
                                "decoded block-history size overflow",
                            )
                        })?;
                if total_decoded_bytes > MAX_HISTORY_DECODED_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        format!("decoded block history exceeds {MAX_HISTORY_DECODED_BYTES} bytes"),
                    ));
                }
                total_loaded = total_loaded.saturating_add(1);
                let duplicate_id = seen_ids
                    .as_mut()
                    .is_some_and(|seen_ids| !seen_ids.insert(block.id));
                if duplicate_id {
                    duplicate_ids = duplicate_ids.saturating_add(1);
                    retained_records_dropped = true;
                    // Runtime lists are keyed by id for selection, deletion,
                    // bookmarks, and eviction. Keep only the newest occurrence
                    // so two processes that emitted the same legacy id cannot
                    // break those parallel structures. This is not a decode
                    // error: Explicit Clear must still be able to recover.
                    if let Some(index) = blocks.iter().position(|existing| existing.id == block.id)
                    {
                        blocks.remove(index);
                        if let Some(cost) = retained_costs.remove(index) {
                            retained_estimated_bytes =
                                retained_estimated_bytes.saturating_sub(cost);
                        }
                    }
                }
                let retained_cost = block.estimated_restored_retained_bytes();
                if keep_limit == 0 || retained_byte_limit.is_some_and(|limit| retained_cost > limit)
                {
                    // A decode permit covers this transient record, but the
                    // retained-result permit may not fit even one row. Keep a
                    // chronological suffix, not an older disconnected prefix.
                    blocks.clear();
                    retained_costs.clear();
                    retained_estimated_bytes = 0;
                    retained_records_dropped = true;
                } else {
                    while blocks.len() >= keep_limit {
                        blocks.pop_front();
                        if let Some(cost) = retained_costs.pop_front() {
                            retained_estimated_bytes =
                                retained_estimated_bytes.saturating_sub(cost);
                        }
                        retained_records_dropped = true;
                    }
                    if let Some(byte_limit) = retained_byte_limit {
                        while !blocks.is_empty()
                            && retained_estimated_bytes
                                .checked_add(retained_cost)
                                .is_none_or(|next| next > byte_limit)
                        {
                            blocks.pop_front();
                            if let Some(cost) = retained_costs.pop_front() {
                                retained_estimated_bytes =
                                    retained_estimated_bytes.saturating_sub(cost);
                            }
                            retained_records_dropped = true;
                        }
                    }
                    retained_estimated_bytes =
                        retained_estimated_bytes.saturating_add(retained_cost);
                    retained_costs.push_back(retained_cost);
                    blocks.push_back(block);
                }
            }
            Err(error) if undecodable_policy == UndecodablePolicy::Skip => {
                undecodable = undecodable.saturating_add(1);
                log::warn!(
                    "load_history: skipping undecodable frame #{frame_index} ({len} bytes): {error}"
                );
            }
            Err(error) => {
                log::warn!(
                    "save_history: refusing to replace history with undecodable frame #{frame_index}: {error}"
                );
                return Err(error);
            }
        }
        frame_index = frame_index.saturating_add(1);
    }

    if undecodable > 0 {
        log::warn!(
            "Skipped {undecodable} block-history record(s) this build cannot decode; they remain unchanged on disk"
        );
    }
    if duplicate_ids > 0 {
        log::warn!(
            "Collapsed {duplicate_ids} duplicate block-history id record(s), keeping each newest occurrence; ordinary deletion authority is revoked"
        );
    }
    Ok(LoadedRecords {
        blocks,
        total_loaded,
        revision,
        fully_decoded: undecodable == 0,
        fully_retained: !retained_records_dropped,
        retained_estimated_bytes,
        seen_ids,
        clear_tombstone,
    })
}

/// A repaired file was validated but its records were not installed into the
/// live document. Refresh identity/tombstone observations without granting
/// authority to delete the unseen records on the immediately following save.
fn record_revalidated_history(
    baselines: &Mutex<HashMap<PathBuf, HistoryBaseline>>,
    reserved: &RefCell<HashSet<u64>>,
    path: PathBuf,
    loaded: LoadedRecords,
) {
    replace_reserved_history_ids(reserved, loaded.seen_ids.unwrap_or_default());
    replace_history_baseline(baselines, path, None, loaded.clear_tombstone);
}

fn validate_history_progress(
    frame_index: usize,
    elapsed: Duration,
    has_frame: bool,
) -> io::Result<()> {
    if elapsed > MAX_HISTORY_DECODE_DURATION {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "block-history decode exceeded {:?}",
                MAX_HISTORY_DECODE_DURATION
            ),
        ));
    }
    if has_frame && frame_index >= MAX_HISTORY_FRAMES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("block history exceeds {MAX_HISTORY_FRAMES} frames"),
        ));
    }
    Ok(())
}

fn block_identity_hash(block: &BlockData) -> u64 {
    let mut hasher = DefaultHasher::new();
    block.id.hash(&mut hasher);
    block.prompt.hash(&mut hasher);
    block.cmd.hash(&mut hasher);
    block.cmd_markup.hash(&mut hasher);
    block.output.hash(&mut hasher);
    block.exit_code.hash(&mut hasher);
    block.line_count.hash(&mut hasher);
    block.start_time_ms.hash(&mut hasher);
    block.end_time_ms.hash(&mut hasher);
    block.duration_ms.hash(&mut hasher);
    block.cwd.hash(&mut hasher);
    block.cols.hash(&mut hasher);
    hasher.finish()
}

/// `estimated_height` is deliberately excluded: it is recomputed for the live
/// viewport after restore and is not part of a command block's identity.
fn same_block_identity(left: &BlockData, right: &BlockData) -> bool {
    left.id == right.id
        && left.prompt == right.prompt
        && left.cmd == right.cmd
        && left.cmd_markup == right.cmd_markup
        && left.output == right.output
        && left.exit_code == right.exit_code
        && left.line_count == right.line_count
        && left.start_time_ms == right.start_time_ms
        && left.end_time_ms == right.end_time_ms
        && left.duration_ms == right.duration_ms
        && left.cwd == right.cwd
        && left.cols == right.cols
}

fn deduplicate_newest(blocks: impl IntoIterator<Item = BlockData>) -> Vec<BlockData> {
    let mut newest_first = Vec::new();
    let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
    let collected = blocks.into_iter().collect::<Vec<_>>();
    for block in collected.into_iter().rev() {
        let hash = block_identity_hash(&block);
        let duplicate = buckets.get(&hash).is_some_and(|indices| {
            indices
                .iter()
                .any(|&index| same_block_identity(&newest_first[index], &block))
        });
        if duplicate {
            continue;
        }
        let index = newest_first.len();
        newest_first.push(block);
        buckets.entry(hash).or_default().push(index);
    }
    newest_first.reverse();
    newest_first
}

/// Merge a potentially stale pane snapshot into the latest locked disk state.
/// Existing order is authoritative; matching incoming records update in place,
/// while genuinely new records append in incoming order. Thus a stale pane can
/// add its own commands without moving old records past commands saved by a
/// different pane in the meantime.
fn merge_stale_snapshot(
    existing: impl IntoIterator<Item = BlockData>,
    incoming: impl IntoIterator<Item = BlockData>,
) -> Vec<BlockData> {
    let mut merged = deduplicate_newest(existing);
    let incoming = deduplicate_newest(incoming);
    let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, block) in merged.iter().enumerate() {
        buckets
            .entry(block_identity_hash(block))
            .or_default()
            .push(index);
    }

    for block in incoming {
        let hash = block_identity_hash(&block);
        let existing_index = buckets.get(&hash).and_then(|indices| {
            indices
                .iter()
                .copied()
                .find(|&index| same_block_identity(&merged[index], &block))
        });
        if let Some(index) = existing_index {
            // Last writer supplies non-identity/derived fields without making a
            // stale record appear newer than concurrently persisted commands.
            merged[index] = block;
        } else {
            let index = merged.len();
            merged.push(block);
            buckets.entry(hash).or_default().push(index);
        }
    }
    merged
}

fn encode_history_frames_bounded(
    blocks: &[BlockData],
    compress: bool,
    max_encoded_record_bytes: usize,
    max_decoded_record_bytes: usize,
    max_frames: usize,
    max_history_bytes: usize,
    max_total_decoded_bytes: usize,
) -> io::Result<Vec<Vec<u8>>> {
    let mut newest_first = Vec::new();
    let mut encoded_bytes = 0usize;
    let mut decoded_bytes = 0usize;

    for block in blocks.iter().rev() {
        if newest_first.len() == max_frames {
            break;
        }
        let body = rkyv::to_bytes::<rkyv::rancor::Error>(block)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let serialized = attach_finished_document(block, &body);
        if serialized.len() > max_decoded_record_bytes {
            log::warn!(
                "save_history: skipping a {} byte block (decoded record limit {})",
                serialized.len(),
                max_decoded_record_bytes
            );
            continue;
        }
        let record = if compress {
            zstd::encode_all(serialized.as_ref(), 3)
                .map_err(|error| io::Error::other(error.to_string()))?
        } else {
            serialized.as_ref().to_vec()
        };
        if record.len() > max_encoded_record_bytes || record.len() > u32::MAX as usize {
            log::warn!(
                "save_history: skipping a {} byte block (encoded record limit {})",
                record.len(),
                max_encoded_record_bytes
            );
            continue;
        }

        let frame_bytes = 4usize.checked_add(record.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::FileTooLarge,
                "block-history frame size overflow",
            )
        })?;
        let Some(next_encoded) = encoded_bytes.checked_add(frame_bytes) else {
            break;
        };
        let Some(next_decoded) = decoded_bytes.checked_add(serialized.len()) else {
            break;
        };
        if next_encoded > max_history_bytes || next_decoded > max_total_decoded_bytes {
            log::warn!("save_history: retaining newest blocks within history byte budgets");
            break;
        }
        encoded_bytes = next_encoded;
        decoded_bytes = next_decoded;
        newest_first.push(record);
    }
    newest_first.reverse();
    Ok(newest_first)
}

#[derive(Debug)]
struct SaveHistoryOutcome {
    revision: HistoryRevision,
    authoritative: bool,
    clear_tombstone: Option<u128>,
}

#[derive(Clone, Copy)]
enum SaveIntent {
    Revision {
        expected_revision: Option<HistoryRevision>,
        observed_clear_tombstone: Option<u128>,
    },
    /// User-invoked Clear Blocks deliberately replaces the complete on-disk
    /// set, even when count/byte-bounded startup restore withheld ordinary
    /// deletion authority from this pane.
    ExplicitReplace,
}

fn save_history_snapshot(
    path: &Path,
    incoming: &[BlockData],
    compress: bool,
    expected_revision: Option<HistoryRevision>,
) -> io::Result<SaveHistoryOutcome> {
    save_history_snapshot_with_intent(
        path,
        incoming,
        compress,
        SaveIntent::Revision {
            expected_revision,
            observed_clear_tombstone: None,
        },
    )
}

fn save_history_snapshot_with_intent(
    path: &Path,
    incoming: &[BlockData],
    compress: bool,
    intent: SaveIntent,
) -> io::Result<SaveHistoryOutcome> {
    let _lock = HistoryFileLock::acquire(path)?;
    // Strict decoding under the lock is essential: replacing a file containing
    // an unknown/corrupt frame would turn a recoverable read problem into data
    // loss. Normal UI loading may still skip such a frame and show the rest.
    let existing = read_history_records(path, compress, usize::MAX, UndecodablePolicy::Reject)?;
    let (authoritative, clear_tombstone) = match intent {
        SaveIntent::Revision {
            expected_revision,
            observed_clear_tombstone,
        } => {
            if observed_clear_tombstone != existing.clear_tombstone {
                // The stale snapshot can contain both inherited pre-Clear
                // records and genuinely new work. This schema has no per-record
                // baseline provenance, so it cannot separate them safely: fail
                // the whole full-output snapshot rather than resurrect cleared
                // data. Command-only JSONL persistence is independent.
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "block history was explicitly cleared after this pane's snapshot; refusing to resurrect stale records",
                ));
            }
            (
                expected_revision.is_some_and(|expected| expected == existing.revision),
                existing.clear_tombstone,
            )
        }
        SaveIntent::ExplicitReplace => (true, Some(new_clear_tombstone())),
    };
    let merged = if authoritative {
        // The pane still owns the exact revision it loaded or last replaced, so
        // removals and Clear Blocks are intentional and remain effective.
        deduplicate_newest(incoming.iter().cloned())
    } else {
        // Another pane/process committed since this pane's baseline. Never let
        // stale absence delete those records; merge only additions/updates.
        merge_stale_snapshot(existing.blocks, incoming.iter().cloned())
    };
    let history_bytes = if clear_tombstone.is_some() {
        MAX_HISTORY_FILE_BYTES.saturating_sub(CLEAR_TOMBSTONE_FRAME_BYTES)
    } else {
        MAX_HISTORY_FILE_BYTES
    };
    let record_frames = MAX_HISTORY_FRAMES.saturating_sub(usize::from(clear_tombstone.is_some()));
    let frames = encode_history_frames_bounded(
        &merged,
        compress,
        MAX_ENCODED_RECORD_BYTES,
        MAX_DECODED_RECORD_BYTES,
        record_frames,
        history_bytes,
        MAX_HISTORY_DECODED_BYTES,
    )?;
    atomic_write(path, |file| {
        if let Some(token) = clear_tombstone {
            let tombstone = encode_clear_tombstone(token);
            file.write_all(&(tombstone.len() as u32).to_le_bytes())?;
            file.write_all(&tombstone)?;
        }
        for record in &frames {
            file.write_all(&(record.len() as u32).to_le_bytes())?;
            file.write_all(record)?;
        }
        Ok(())
    })?;
    let (_, metadata) = open_history_file(path)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("history disappeared after atomic write: {}", path.display()),
        )
    })?;
    Ok(SaveHistoryOutcome {
        revision: HistoryRevision::from_metadata(&metadata),
        authoritative,
        clear_tombstone,
    })
}

fn execute_history_saves(
    baselines: &Mutex<HashMap<PathBuf, HistoryBaseline>>,
    pending: &Mutex<VecDeque<HistoryTarget>>,
    blocks: &[BlockData],
    saves: Vec<PlannedHistorySave>,
) -> io::Result<()> {
    for save in saves {
        let intent = if save.explicit_replace {
            SaveIntent::ExplicitReplace
        } else {
            let (expected_revision, observed_clear_tombstone) = {
                let baselines = baselines
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                baseline_observation(&baselines, &save.target.path)
            };
            SaveIntent::Revision {
                expected_revision,
                observed_clear_tombstone,
            }
        };
        let outcome = save_history_snapshot_with_intent(
            &save.target.path,
            blocks,
            save.target.compress,
            intent,
        )?;
        // A stale merge deliberately does not grant this pane deletion
        // authority over records it never loaded. The path still retains its
        // observed tombstone so a later Clear cannot be bypassed.
        replace_history_baseline(
            baselines,
            save.target.path.clone(),
            outcome.authoritative.then_some(outcome.revision),
            outcome.clear_tombstone,
        );
        if save.explicit_replace {
            // Consume only after this exact bound target was atomically
            // replaced. Failure above leaves it armed for Undo or Drop.
            if !consume_succeeded_pending(pending, &save.target) {
                return Err(io::Error::other(
                    "completed history Clear target no longer matches the pending queue",
                ));
            }
        }
    }
    Ok(())
}

/// Hand a planned Block-history save batch to the shared persistence worker
/// under [`BLOCK_HISTORY_PERSIST_OPERATION`], matching forge's labeled enqueue
/// so worker failures reach the sticky Retry bar via `drain_failures`.
///
/// Baselines and pending Clears are `Arc<Mutex<_>>` so the worker can commit
/// revision / tombstone authority after a successful write without bouncing
/// back through the GTK thread. One job runs the whole planned batch in order
/// (Clear-queue stop-on-first-error). Coalesce ordinary saves by their last
/// target. During window shutdown, every pane's final batch must reach the
/// writer, including panes using the same history file.
fn enqueue_history_saves(
    baselines: Arc<Mutex<HashMap<PathBuf, HistoryBaseline>>>,
    pending: Arc<Mutex<VecDeque<HistoryTarget>>>,
    blocks: Vec<BlockData>,
    saves: Vec<PlannedHistorySave>,
    closing: bool,
    checkpoint: &HistoryCheckpoint,
) -> io::Result<()> {
    if saves.is_empty() {
        return Ok(());
    }
    let key_path = &saves.last().expect("non-empty saves").target.path;
    let key = if closing {
        PersistenceKey::unique_for_path("block-history", key_path)
    } else {
        PersistenceKey::for_path("block-history", key_path)
    };
    let estimated_bytes = estimated_snapshot_retained_bytes(&blocks, blocks.capacity());
    persistence::enqueue_weighted(
        key,
        BLOCK_HISTORY_PERSIST_OPERATION,
        estimated_bytes,
        checkpoint.track_write(move || execute_history_saves(&baselines, &pending, &blocks, saves)),
    )
}

const ZONE_HISTORY_NOTICE_NAME: &str = "zone-history-recovery-notice";

#[derive(Clone, Copy)]
pub(super) enum LegacyHistoryKind {
    Block,
    Unified,
}

impl LegacyHistoryKind {
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Block => "Shared Block History",
            Self::Unified => "Shared Unified History",
        }
    }
}

enum LegacyHistory {
    Blocks(LoadedRecords, persistence::EstimatedBytesReservation),
    Zones(String, bool),
}

fn clear_archived_card(content: &gtk::Box) {
    if let Some(card) = content.first_child().and_downcast::<gtk::Box>() {
        content.remove(&card);
        super::WidgetPool::teardown(&card);
    }
}

fn show_archived_blocks(
    content: &gtk::Box,
    status: &gtk::Label,
    archive: (LoadedRecords, persistence::EstimatedBytesReservation),
    config: crate::config::Config,
) {
    let (loaded, _) = &archive;
    let incomplete = !loaded.fully_decoded
        || !loaded.fully_retained
        || loaded.blocks.len() < loaded.total_loaded;
    if loaded.blocks.is_empty() {
        status.set_label(if incomplete {
            "No readable records within the archive limits."
        } else {
            "No archived records."
        });
        return;
    }
    if incomplete {
        status.set_label("Showing the most recent readable records within the archive limits.");
    } else {
        status.set_visible(false);
    }
    let names: Vec<_> = loaded
        .blocks
        .iter()
        .map(|block| {
            if block.is_background() {
                "Background output".to_owned()
            } else {
                jterm_core::review_input::safe_inline_display(&block.cmd, 120)
            }
        })
        .collect();
    let labels: Vec<_> = names.iter().map(String::as_str).collect();
    let picker = gtk::DropDown::from_strings(&labels);
    picker.update_property(&[gtk::accessible::Property::Label("Archived command")]);
    picker.set_selected((labels.len() - 1) as u32);
    content.append(&picker);
    let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card.connect_unrealize(clear_archived_card);
    let scroll = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .child(&card)
        .build();
    content.append(&scroll);

    let show = move |index: u32| {
        clear_archived_card(&card);
        let (records, _budget) = &archive;
        let Some(record) = records.blocks.get(index as usize) else {
            return;
        };
        let cols = super::bounded_finished_vte_columns(if record.cols == 0 {
            80
        } else {
            i64::from(record.cols)
        });
        let finished = super::FinishedBlock::from_retained(record, &config, cols, None);
        finished.set_lifecycle(
            record.lifecycle_health(),
            record.lifecycle_notice().as_deref(),
        );
        finished.set_output_head_dropped(record.output_head_dropped);
        finished.header_row.set_tooltip_text(None);
        finished.action_box.set_visible(false);
        card.append(finished.widget());
    };
    show(picker.selected());
    picker.connect_selected_notify(move |picker| show(picker.selected()));
}

fn zone_history_notice(message: &str, details: &str) -> gtk::Box {
    let notice = gtk::Box::new(gtk::Orientation::Vertical, 4);
    notice.set_widget_name(ZONE_HISTORY_NOTICE_NAME);
    notice.add_css_class("block-finished");
    notice.add_css_class("block-assistant");
    notice.set_hexpand(true);
    notice.set_tooltip_text(Some(details));
    let label = gtk::Label::new(Some(message));
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    label.set_max_width_chars(72);
    label.set_xalign(0.0);
    label.set_margin_start(12);
    label.set_margin_end(12);
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    notice.append(&label);
    notice
}

#[allow(dead_code)]
impl TermView {
    pub(super) fn legacy_history_archives(&self) -> Vec<(LegacyHistoryKind, PathBuf)> {
        let config = self.config.borrow();
        let Some(path) = config.block_history_path.as_deref() else {
            return Vec::new();
        };
        let base = history_path(path);
        let zones = legacy_zone_path(&base);
        [
            (LegacyHistoryKind::Block, Some(base)),
            (LegacyHistoryKind::Unified, zones),
        ]
        .into_iter()
        .filter_map(|(kind, path)| path.map(|path| (kind, path)))
        .filter(|(_, path)| path.symlink_metadata().is_ok())
        .collect()
    }

    pub(super) fn open_legacy_history(&self, kind: LegacyHistoryKind, path: PathBuf) {
        let config = self.config.borrow().clone();
        let read_limit =
            (config.lazy_load_threshold as usize).min(config.max_visible_blocks as usize);
        let compressed = config.block_history_compress;
        let window = gtk::Window::builder()
            .title(kind.title())
            .default_width(760)
            .default_height(520)
            .modal(true)
            .destroy_with_parent(true)
            .build();
        if let Some(parent) = self.root.root().and_downcast::<gtk::Window>() {
            window.set_transient_for(Some(&parent));
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        content.set_margin_start(12);
        content.set_margin_end(12);
        content.set_margin_top(12);
        content.set_margin_bottom(12);
        let description = gtk::Label::new(Some("Archived records with unknown pane ownership"));
        description.set_xalign(0.0);
        content.append(&description);
        let status = gtk::Label::new(Some("Loading history…"));
        status.set_xalign(0.0);
        status.set_wrap(true);
        content.append(&status);
        window.set_child(Some(&content));

        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let key = PersistenceKey::unique_for_path("legacy-history-read", &path);
        let queued = persistence::enqueue(key, "Read shared history archive", move || {
            let result = match kind {
                LegacyHistoryKind::Block => {
                    read_history_records_reserved(&path, compressed, read_limit)
                        .map(|(records, budget)| LegacyHistory::Blocks(records, budget))
                }
                LegacyHistoryKind::Unified => zone_history::legacy_archive_text(&path)
                    .map(|(text, limited)| LegacyHistory::Zones(text, limited)),
            };
            let _ = send.send(result);
            Ok(())
        });
        if let Err(error) = queued {
            status.set_label(&format!("Unable to open the archive. {error}"));
        } else {
            let weak_content = content.downgrade();
            glib::timeout_add_local(Duration::from_millis(20), move || {
                let Some(content) = weak_content.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                match receive.try_recv() {
                    Ok(Ok(LegacyHistory::Blocks(records, budget))) => {
                        show_archived_blocks(&content, &status, (records, budget), config.clone());
                    }
                    Ok(Ok(LegacyHistory::Zones(text, limited))) => {
                        if text.is_empty() {
                            status.set_label("No archived records.");
                        } else {
                            status.set_visible(limited);
                            status.set_label(
                                "Showing the most recent records within the archive limits.",
                            );
                            let view = gtk::TextView::builder()
                                .editable(false)
                                .monospace(true)
                                .build();
                            view.buffer().set_text(&text);
                            content.append(
                                &gtk::ScrolledWindow::builder()
                                    .vexpand(true)
                                    .child(&view)
                                    .build(),
                            );
                        }
                    }
                    Ok(Err(error)) => {
                        status.set_label(&format!("Unable to read the archive. {error}"))
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        return glib::ControlFlow::Continue
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        status.set_label("Unable to read the archive.")
                    }
                }
                glib::ControlFlow::Break
            });
        }
        window.present();
    }

    /// A reconnect replaces the frontend of this pane after its previous PTY
    /// has drained. Preserve its visible history and the authority of any
    /// queued writes so the replacement never restores an older disk snapshot.
    pub(crate) fn history_for_reconnect(&self) -> PaneHistoryInit {
        PaneHistoryInit {
            id: self.history_id,
            handoff: self
                .render_backend
                .persists_block_history()
                .then(|| BlockHistoryHandoff {
                    blocks: self.block_data.borrow().clone(),
                    reserved_ids: self.reserved_history_block_ids.borrow().clone(),
                    baselines: Arc::clone(&self.history_baselines),
                    outcome: self.history_load_outcome.borrow().clone(),
                    pending_clear: Arc::clone(&self.history_explicit_replace_pending),
                }),
        }
    }

    pub(crate) fn retire_history_after_reconnect(&self) {
        // The handoff owns future saves once the replacement has launched.
        if self.render_backend.persists_block_history() {
            self.history_close_started.set(true);
        }
    }

    pub(super) fn restore_history_handoff(&mut self, handoff: BlockHistoryHandoff) {
        self.history_baselines = handoff.baselines;
        self.history_explicit_replace_pending = handoff.pending_clear;
        *self.history_load_outcome.get_mut() = handoff.outcome;
        replace_reserved_history_ids(&self.reserved_history_block_ids, handoff.reserved_ids);
        mutate_block_data_and_redraw(
            &self.block_data,
            self.failure_marker_redraw.as_ref(),
            |blocks| *blocks = handoff.blocks,
        );
    }

    /// Bind deletion authority to the target selected when the user invoked
    /// Clear. Older failed targets stay first; exact repeats are coalesced.
    pub(super) fn arm_history_explicit_replace(&self) {
        let target = {
            let config = self.config.borrow();
            configured_history_target(
                config.block_history_path.as_deref(),
                config.block_history_compress,
                self.history_id,
            )
        };
        enqueue_pending_clear(&self.history_explicit_replace_pending, target);
    }

    /// Keep the bounded zone document separate from the same pane's Block data.
    fn zone_history_path(&self) -> Option<PathBuf> {
        let config = self.config.borrow();
        let base = history_path(config.block_history_path.as_deref()?);
        // Resolve relative configuration against the current directory for
        // each observation, so save authority cannot follow a cwd change.
        let base = if base.is_absolute() {
            base
        } else {
            std::env::current_dir().ok()?.join(base)
        };
        scoped_history_path(&base, self.history_id, "zones")
    }

    /// Persist the backend's bounded zone document. Encoding is small and
    /// bounded by construction, so it stays on this thread rather than joining
    /// the Block history's revision/baseline protocol, which guards a format
    /// this document deliberately does not share.
    fn save_zone_history(&self) -> io::Result<()> {
        let Some(zones) = self.render_backend.zone_replay_snapshot(
            zone_history::MAX_RESTORED_ZONES,
            zone_history::MAX_RESTORED_SNAPSHOT_BYTES,
        ) else {
            return Ok(());
        };
        let Some(path) = self.zone_history_path() else {
            return Ok(());
        };
        // This path also runs from Drop. Keep shutdown file I/O separate from
        // notice rendering; a failed restore already left a persistent notice.
        self.zone_persistence.borrow().save(&path, zones)
    }

    /// Replay this pane's persisted zones onto the surface before any PTY
    /// byte reaches it. A failed read keeps the pane usable, but revokes this
    /// path's save authority and leaves a persistent recovery notice so an
    /// empty close or later live output cannot erase the unread document.
    fn restore_zone_history(&self) {
        let Some(path) = self.zone_history_path() else {
            return;
        };
        let (result, refusal) = {
            let mut state = self.zone_persistence.borrow_mut();
            let result = state.restore(&path);
            (result, state.save_refusal(&path))
        };
        let zones = match result {
            Ok(zones) => zones,
            Err(error) => {
                log::warn!("zone history not restored from {}: {error}", path.display());
                let message = refusal.expect("a failed restore never grants save authority");
                self.show_zone_history_notice(&path, &message, &error);
                return;
            }
        };
        if let Some(message) = refusal {
            self.show_zone_history_notice(
                &path,
                &message,
                &io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    "history exceeded restore limits",
                ),
            );
        } else {
            self.clear_zone_history_notice();
        }
        if zones.is_empty() {
            return;
        }
        let restored = self.render_backend.replay_zone_snapshot(zones);
        log::debug!("restored {restored} zones from {}", path.display());
    }

    fn clear_zone_history_notice(&self) {
        let mut child = self.notice_dock.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if widget.widget_name() == ZONE_HISTORY_NOTICE_NAME {
                self.remove_inline_notice(&widget);
            }
        }
    }

    fn show_zone_history_notice(&self, path: &Path, message: &str, error: &io::Error) {
        self.clear_zone_history_notice();
        let details = crate::review_input::safe_inline_display(
            &format!("{}: {error}", path.display()),
            2 * 1024,
        );
        let notice = zone_history_notice(message, &details);
        self.insert_inline_notice(notice.upcast_ref());
    }

    /// Re-attempt whatever this pane's Block history is stuck on.
    ///
    /// A save that refused because the *load* failed cannot be fixed by saving
    /// again — that refusal is the whole point. Those panes revalidate the load
    /// without reinstalling cards (live blocks may already exist), then save.
    /// Every other failure is a save that can simply be tried again.
    ///
    /// ReloadFirst is sync (anvil has no background history load): probe the
    /// file, update baselines / reserved ids, flip the outcome to Loaded, and
    /// only then enqueue a labeled save. Forge's ReloadFirst starts an async
    /// load and returns; the ordinary save path picks up from its result.
    pub(crate) fn retry_history_persistence(&self) -> io::Result<()> {
        // Revalidation updates the outcome; do not keep the scrutinee's
        // RefCell borrow alive through the selected match arm.
        let action = history_retry_action(&self.history_load_outcome.borrow());
        match action {
            HistoryRetryAction::ReloadFirst => {
                self.revalidate_failed_history_load()?;
                self.save_history()
            }
            HistoryRetryAction::SaveAgain => self.save_history(),
        }
    }

    /// Lift a Failed load by probing the file again without push_back restore.
    ///
    /// Cards already on screen stay put: Retry must not resurrect a corrupt
    /// snapshot under live blocks the user is looking at. Baselines and
    /// reserved ids still refresh so the following save has current revision /
    /// tombstone authority.
    fn revalidate_failed_history_load(&self) -> io::Result<()> {
        if !self.render_backend.persists_block_history() {
            *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Idle;
            return Ok(());
        }
        let (target, load_limit) = {
            let config = self.config.borrow();
            (
                configured_history_target(
                    config.block_history_path.as_deref(),
                    config.block_history_compress,
                    self.history_id,
                ),
                (config.lazy_load_threshold as usize).min(config.max_visible_blocks as usize),
            )
        };
        let Some(target) = target else {
            self.reserved_history_block_ids.borrow_mut().clear();
            *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Idle;
            return Ok(());
        };
        let (loaded, _reservation) =
            match read_history_records_reserved(&target.path, target.compress, load_limit) {
                Ok(loaded) => loaded,
                Err(error) => {
                    *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Failed {
                        kind: error.kind(),
                        message: Arc::from(error.to_string()),
                    };
                    return Err(error);
                }
            };
        debug_assert_eq!(
            _reservation.estimated_bytes(),
            loaded.retained_estimated_bytes
        );
        record_revalidated_history(
            &self.history_baselines,
            &self.reserved_history_block_ids,
            target.path,
            loaded,
        );
        *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Loaded;
        Ok(())
    }

    fn live_history_checkpoint_enabled(&self) -> bool {
        !self.history_close_started.get()
            && self.render_backend.persists_block_history()
            && self.config.borrow().block_history_path.is_some()
    }

    pub(crate) fn arm_completed_history_checkpoint(self: &Rc<Self>) {
        let pane = Rc::downgrade(self);
        self.block_finished_callbacks
            .borrow_mut()
            .push(BlockFinishedCallback::Checkpoint(Box::new(move || {
                let Some(view) = pane
                    .upgrade()
                    .filter(|view| view.live_history_checkpoint_enabled())
                else {
                    return;
                };
                let pane = pane.clone();
                view.history_checkpoint.schedule(move || {
                    if let Some(view) = pane
                        .upgrade()
                        .filter(|view| view.live_history_checkpoint_enabled())
                    {
                        if let Err(error) = view.save_history() {
                            log::warn!("checkpoint completed Block history: {error}");
                            crate::history_notice::park_sync_block_history_failure(&error);
                        }
                    }
                });
            })));
    }

    /// Queue the last pane snapshot while the persistence worker still accepts work.
    pub(crate) fn save_history_before_close(&self) {
        self.finish_ordered_reads_before_close();
        if self.history_close_started.replace(true) {
            return;
        }
        if let Err(err) = self.save_history() {
            log::warn!("save block history on close: {err}");
            crate::history_notice::park_sync_block_history_failure(&err);
        }
    }

    /// Save block history without risking truncation of the last good snapshot.
    ///
    /// Snapshots live blocks on the GTK thread, then enqueues the write under
    /// [`BLOCK_HISTORY_PERSIST_OPERATION`] so worker refusals drain onto the
    /// sticky Block-history bar. Admission refusals and ordinary Failed-load
    /// overwrite refusals still return synchronously for callers that park
    /// them. An armed Explicit Clear is the user's answer to a Failed load
    /// (matching forge's ExplicitReplace bypass), so it is not refused — and
    /// the Failed outcome is lifted to Idle so Retry becomes SaveAgain once
    /// the replacement is queued.
    pub fn save_history(&self) -> io::Result<()> {
        // A backend that does not own the Block card document persists its own
        // bounded zone document instead, on a sibling path, so neither
        // representation can overwrite the other.
        if !self.render_backend.persists_block_history() {
            return self.save_zone_history();
        }
        let configured = {
            let config = self.config.borrow();
            configured_history_target(
                config.block_history_path.as_deref(),
                config.block_history_compress,
                self.history_id,
            )
        };
        let (saves, has_pending_clear) = {
            let pending = self
                .history_explicit_replace_pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let has_pending_clear = !pending.is_empty();
            (plan_history_saves(&pending, configured), has_pending_clear)
        };
        if saves.is_empty() {
            return Ok(());
        }
        if has_pending_clear {
            // Clear answers the fail-closed load. Lift before enqueue so a
            // later Retry / ordinary save is not stuck on the old refusal
            // while the ExplicitReplace job is already in flight.
            if matches!(
                *self.history_load_outcome.borrow(),
                HistoryLoadOutcome::Failed { .. }
            ) {
                *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Idle;
            }
        } else if let Some(error) = refuse_save_for_failed_load(&self.history_load_outcome.borrow())
        {
            return Err(error);
        }

        let records = self.render_backend.records();
        let Some(block_data) = records.block_data() else {
            return Ok(());
        };
        let blocks = block_data.iter().cloned().collect::<Vec<_>>();
        enqueue_history_saves(
            Arc::clone(&self.history_baselines),
            Arc::clone(&self.history_explicit_replace_pending),
            blocks,
            saves,
            self.history_close_started.get(),
            &self.history_checkpoint,
        )
    }

    /// Load only the configured number of most-recent history records.
    pub fn load_history(&self) -> io::Result<()> {
        // A backend without the Block card document restores its own bounded
        // zone document instead. That replay is synchronous on purpose: it
        // must reach the surface before the shell's first prompt, or restored
        // rows would land under output they precede.
        if !self.render_backend.persists_block_history() {
            self.restore_zone_history();
            return Ok(());
        }
        let (target, load_limit) = {
            let config = self.config.borrow();
            (
                configured_history_target(
                    config.block_history_path.as_deref(),
                    config.block_history_compress,
                    self.history_id,
                ),
                (config.lazy_load_threshold as usize).min(config.max_visible_blocks as usize),
            )
        };
        let Some(target) = target else {
            self.reserved_history_block_ids.borrow_mut().clear();
            *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Idle;
            return Ok(());
        };

        // The reservation is held until the restored blocks are installed
        // below: the restore charges the persistence byte budget for exactly
        // the bytes it retains, and a pressured budget narrows this load
        // instead of starving a queued save.
        let (loaded, _reservation) =
            match read_history_records_reserved(&target.path, target.compress, load_limit) {
                Ok(loaded) => loaded,
                Err(error) => {
                    *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Failed {
                        kind: error.kind(),
                        message: Arc::from(error.to_string()),
                    };
                    return Err(error);
                }
            };
        let LoadedRecords {
            blocks: recent_blocks,
            total_loaded,
            revision,
            fully_decoded,
            fully_retained,
            retained_estimated_bytes,
            seen_ids,
            clear_tombstone,
        } = loaded;
        debug_assert_eq!(_reservation.estimated_bytes(), retained_estimated_bytes);
        let seen_ids = seen_ids.unwrap_or_default();
        let max_seen_id = seen_ids.iter().copied().max();
        replace_reserved_history_ids(&self.reserved_history_block_ids, seen_ids);
        replace_history_baseline(
            &self.history_baselines,
            target.path,
            (fully_decoded && fully_retained).then_some(revision),
            clear_tombstone,
        );
        if let Some(max_id) = max_seen_id {
            // Every decoded id (including omitted records) was reserved during
            // the scan; report the maximum without forcing a hostile high id
            // to jump the monotonic live allocator near overflow.
            log::debug!("Loaded Block history ids through {max_id}");
        }

        if total_loaded > recent_blocks.len() {
            log::info!(
                "Lazy loading history: keeping {} recent blocks out of {} total",
                recent_blocks.len(),
                total_loaded
            );
        }

        let start_index = total_loaded.saturating_sub(recent_blocks.len());
        mutate_block_data_and_redraw(
            &self.block_data,
            self.failure_marker_redraw.as_ref(),
            |blocks| {
                for (offset, block) in recent_blocks.into_iter().enumerate() {
                    log::debug!(
                        "Loaded historical block #{}: prompt={:?}, cmd={:?}, output_len={}, exit_code={:?}",
                        start_index + offset,
                        block.prompt,
                        block.cmd,
                        block.output.len(),
                        block.exit_code
                    );
                    blocks.push_back(block);
                }
            },
        );
        *self.history_load_outcome.borrow_mut() = HistoryLoadOutcome::Loaded;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        atomic_write, baseline_observation, consume_succeeded_pending, decode_block_record,
        decode_clear_tombstone, decode_record, encode_clear_tombstone,
        encode_history_frames_bounded, enqueue_history_saves, enqueue_pending_clear,
        execute_history_saves, expand_home_prefix_with, history_retry_action, lock_file_name,
        plan_history_saves, push_bounded_back, read_history_records, read_history_records_reserved,
        read_history_records_with_retained_budget, record_revalidated_history,
        refuse_save_for_failed_load, replace_history_baseline, replace_reserved_history_ids,
        save_history_snapshot, save_history_snapshot_with_intent, validate_history_progress,
        HistoryFileLock, HistoryLoadOutcome, HistoryRetryAction, HistoryRevision, HistoryTarget,
        SaveIntent, UndecodablePolicy, BLOCK_HISTORY_PERSIST_OPERATION,
        CLEAR_TOMBSTONE_FRAME_BYTES, MAX_HISTORY_DECODE_DURATION, MAX_HISTORY_FILE_BYTES,
        MAX_HISTORY_FRAMES,
    };
    use crate::block_view::BlockData;
    use crate::history_notice::persistence_failure_surface;
    use crate::history_notice::PersistenceFailureSurface;
    use crate::persistence;
    use relm4::gtk;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::ffi::CString;
    use std::fs;
    use std::io::{self, Write as _};
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    #[test]
    #[ignore = "requires isolated GTK display; inert PTY only"]
    fn unified_failed_restore_preserves_original_bytes_on_save_and_drop() {
        use relm4::gtk;
        gtk::init().expect("GTK display");
        for original in [
            br#"{"version":2,"future_payload":true}"#.as_slice(),
            br#"{"version":1,"zones":["#.as_slice(),
        ] {
            let directory = TestDir::new("unified-failed-restore");
            let mut config = crate::config::Config::safe_defaults();
            config.block_history_path = Some(
                directory
                    .0
                    .join("history.bin")
                    .to_string_lossy()
                    .into_owned(),
            );
            let view = super::TermView::new_with_spawner(
                &config,
                &crate::config::TerminalMode::Unified,
                &["inert-fixture-never-executed".to_string()],
                None,
                false,
                Some("fixture"),
                Default::default(),
                "fixture-token",
                &[],
                &[],
                |_, _, _, _| crate::pty::OwnedPty::from_openpty(Some(false)),
            )
            .expect("real pane with inert PTY");
            let path = view.zone_history_path().unwrap();
            fs::write(&path, original).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            view.load_history().unwrap();
            let result = view.save_history();
            assert!(
                result.is_err(),
                "failed restore must refuse save: {result:?}"
            );
            assert_eq!(fs::read(&path).unwrap(), original);
            drop(view);
            assert_eq!(
                fs::read(&path).unwrap(),
                original,
                "Drop must preserve unread bytes"
            );
        }
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn failed_zone_history_notice_wraps_and_explains_recovery() {
        use gtk::prelude::*;
        gtk::init().expect("GTK display");
        let message = "Unified history is not being saved because its format is not supported \
                       by this version. Existing files are kept. Repair or move the history \
                       file, then reopen this pane.";
        let notice =
            super::zone_history_notice(message, "/tmp/session-zones.json: unsupported version");
        let window = gtk::Window::builder()
            .default_width(360)
            .default_height(180)
            .child(&notice)
            .build();
        window.present();
        let context = gtk::glib::MainContext::default();
        for _ in 0..40 {
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let label = notice
            .first_child()
            .unwrap()
            .downcast::<gtk::Label>()
            .unwrap();
        assert_eq!(label.text(), message);
        assert!(label.wraps());
        assert!(
            !label.is_focusable(),
            "a recovery notice must not become a new focus target"
        );
        assert!(label.layout().line_count() > 1);
        assert!(notice.width() > 0 && notice.width() <= window.width());
        assert_eq!(notice.widget_name(), super::ZONE_HISTORY_NOTICE_NAME);
        assert!(notice
            .tooltip_text()
            .unwrap()
            .contains("session-zones.json"));
        if let Some(path) = std::env::var_os("ANVIL_HISTORY_NOTICE_SCREENSHOT") {
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
            let node = snapshot.to_node().expect("notice render node");
            let renderer = gtk::gsk::Renderer::for_surface(&window.surface().unwrap())
                .expect("notice renderer");
            renderer
                .render_texture(&node, None)
                .save_to_png(path)
                .unwrap();
            renderer.unrealize();
        }
        window.close();
    }

    fn inert_unified_history_view(directory: &Path, max_blocks: u32) -> Rc<super::TermView> {
        let mut config = crate::config::Config::safe_defaults();
        config.block_history_path =
            Some(directory.join("history.bin").to_string_lossy().into_owned());
        config.max_visible_blocks = max_blocks;
        Rc::new(
            super::TermView::new_with_spawner(
                &config,
                &crate::config::TerminalMode::Unified,
                &["inert-fixture-never-executed".to_string()],
                None,
                false,
                Some("history-fixture"),
                super::PaneHistoryInit::new(Some(uuid::Uuid::from_u128(
                    0x61965a87_5aea_4622_9851_d0d0608ab7be,
                ))),
                "fixture-token",
                &[],
                &[],
                |_argv, _cwd, _env, _token| crate::pty::OwnedPty::from_openpty(Some(false)),
            )
            .expect("real Unified pane over an inert PTY"),
        )
    }

    fn write_native_zone_fixture(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn mount_native_history_view(view: &Rc<super::TermView>) -> gtk::Window {
        use gtk::prelude::*;
        let window = gtk::Window::builder()
            .default_width(480)
            .default_height(240)
            .child(&view.widget())
            .build();
        window.present();
        let context = gtk::glib::MainContext::default();
        for _ in 0..10 {
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        window
    }

    fn close_native_history_view(window: gtk::Window, view: Rc<super::TermView>) {
        use gtk::prelude::*;
        window.set_child(None::<&gtk::Widget>);
        window.close();
        let weak = Rc::downgrade(&view);
        drop(view);
        assert!(weak.upgrade().is_none(), "TermView::drop must actually run");
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn unified_pane_lifecycle_preserves_failed_and_incomplete_restore_bytes() {
        use gtk::prelude::*;
        gtk::init().expect("GTK display");
        let limited = serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "zones": [{"cmd": "x".repeat(super::zone_history::MAX_RESTORED_SNAPSHOT_BYTES + 1)}]
        }))
        .unwrap();
        for original in [
            br#"{"version":2,"future_payload":true}"#.to_vec(),
            br#"{"version":1,"zones":["#.to_vec(),
            limited,
        ] {
            for later_save in [false, true] {
                let directory = TestDir::new("native-unified-preserve");
                let view = inert_unified_history_view(directory.path(), 200);
                let path = view.zone_history_path().unwrap();
                write_native_zone_fixture(&path, &original);
                let window = mount_native_history_view(&view);
                view.load_history().unwrap();
                assert!(view.notice_dock.is_visible());
                assert_eq!(
                    view.notice_dock.first_child().unwrap().widget_name(),
                    super::ZONE_HISTORY_NOTICE_NAME
                );
                assert!(view.save_history().is_err());
                assert_eq!(fs::read(&path).unwrap(), original);
                let expected = if later_save {
                    // Insert inert record data through the real Unified backend;
                    // no command or shell is executed by this persistence test.
                    let zone = serde_json::from_str(
                        r#"{"cmd":"later live record","output":"kept in memory"}"#,
                    )
                    .unwrap();
                    assert_eq!(view.render_backend.replay_zone_snapshot(vec![zone]), 1);
                    assert!(view.save_history().is_err());
                    assert_eq!(fs::read(&path).unwrap(), original);
                    let repaired =
                        br#"{"version":1,"zones":[{"cmd":"repaired on disk"}]}"#.to_vec();
                    write_native_zone_fixture(&path, &repaired);
                    assert!(view.retry_history_persistence().is_err());
                    assert_eq!(fs::read(&path).unwrap(), repaired);
                    repaired
                } else {
                    original.clone()
                };
                close_native_history_view(window, view);
                assert_eq!(
                    fs::read(&path).unwrap(),
                    expected,
                    "Drop must preserve the source bytes"
                );
                if later_save {
                    let recovered = inert_unified_history_view(directory.path(), 200);
                    let window = mount_native_history_view(&recovered);
                    let zones = recovered
                        .render_backend
                        .zone_replay_snapshot(64, 4 * 1024 * 1024)
                        .unwrap();
                    assert_eq!(zones[0].cmd, "repaired on disk");
                    assert!(recovered.notice_dock.first_child().is_none());
                    recovered.save_history().unwrap();
                    close_native_history_view(window, recovered);
                    let saved: serde_json::Value =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    assert_eq!(saved["zones"][0]["cmd"], "repaired on disk");
                }
            }
        }
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn unified_pane_fresh_drop_reopen_and_runtime_retention_remain_writable() {
        use gtk::prelude::*;
        gtk::init().expect("GTK display");
        let directory = TestDir::new("native-unified-fresh");
        let fresh = inert_unified_history_view(directory.path(), 200);
        let path = fresh.zone_history_path().unwrap();
        let window = mount_native_history_view(&fresh);
        fresh.load_history().unwrap();
        assert!(fresh.notice_dock.first_child().is_none());
        let zone =
            serde_json::from_str(r#"{"cmd":"fresh persisted record","output":"retained output"}"#)
                .unwrap();
        assert_eq!(fresh.render_backend.replay_zone_snapshot(vec![zone]), 1);
        // Deliberately rely on Drop, not an explicit save, for this first write.
        close_native_history_view(window, fresh);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["zones"][0]["cmd"], "fresh persisted record");

        let reopened = inert_unified_history_view(directory.path(), 200);
        let window = mount_native_history_view(&reopened);
        let restored = reopened
            .render_backend
            .zone_replay_snapshot(64, 4 * 1024 * 1024)
            .unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].cmd, "fresh persisted record");
        assert!(reopened.notice_dock.first_child().is_none());
        reopened.save_history().unwrap();
        close_native_history_view(window, reopened);

        // The decoder restored both records completely. Applying the user's
        // smaller live max_visible_blocks afterward is intentional runtime
        // retention, not the incomplete-decode state which blocks saves.
        write_native_zone_fixture(
            &path,
            br#"{"version":1,"zones":[{"cmd":"older"},{"cmd":"newer"}]}"#,
        );
        let limited_runtime = inert_unified_history_view(directory.path(), 1);
        let window = mount_native_history_view(&limited_runtime);
        assert!(limited_runtime.notice_dock.first_child().is_none());
        limited_runtime.save_history().unwrap();
        close_native_history_view(window, limited_runtime);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["zones"].as_array().unwrap().len(), 1);
        assert_eq!(saved["zones"][0]["cmd"], "newer");

        write_native_zone_fixture(&path, br#"{"version":1,"zones":[]}"#);
        let empty = inert_unified_history_view(directory.path(), 200);
        let window = mount_native_history_view(&empty);
        assert!(empty.notice_dock.first_child().is_none());
        close_native_history_view(window, empty);
        assert!(
            !path.exists(),
            "a genuinely empty restored session may remove its file"
        );
    }

    #[test]
    #[ignore = "requires isolated GTK process; changes only its private current directory"]
    fn unified_relative_path_authority_does_not_follow_a_cwd_change() {
        gtk::init().expect("GTK display");
        struct RestoreCwd(PathBuf);
        impl Drop for RestoreCwd {
            fn drop(&mut self) {
                std::env::set_current_dir(&self.0).unwrap();
            }
        }
        let _restore = RestoreCwd(std::env::current_dir().unwrap());
        let first = TestDir::new("relative-first");
        let second = TestDir::new("relative-second");
        std::env::set_current_dir(first.path()).unwrap();
        let view = inert_unified_history_view(first.path(), 200);
        view.config.borrow_mut().block_history_path = Some("history.bin".into());
        view.load_history().unwrap();
        let first_path = view.zone_history_path().unwrap();
        assert!(first_path.is_absolute());
        std::env::set_current_dir(second.path()).unwrap();
        let second_path = view.zone_history_path().unwrap();
        assert_ne!(first_path, second_path);
        let original = br#"{"version":99,"future_payload":true}"#;
        write_native_zone_fixture(&second_path, original);
        assert!(view.save_history().is_err());
        assert!(view.retry_history_persistence().is_err());
        drop(view);
        assert_eq!(fs::read(&second_path).unwrap(), original);
    }

    #[test]
    #[ignore = "requires an isolated GTK process; real pane over inert PTY"]
    fn block_history_retry_handles_failed_and_repaired_files_without_panicking() {
        use gtk::prelude::*;
        gtk::init().expect("GTK display");
        for repaired in [false, true] {
            let directory = TestDir::new("native-block-retry");
            let base = directory.path().join("history.bin");
            let history = super::PaneHistoryInit::default();
            let path = super::scoped_history_path(&base, history.id, "blocks").unwrap();
            write_native_zone_fixture(&path, &[0xff]);
            let mut config = crate::config::Config::safe_defaults();
            config.block_history_path = Some(base.to_string_lossy().into_owned());
            config.block_history_compress = false;
            let view = Rc::new(
                super::TermView::new_with_spawner(
                    &config,
                    &crate::config::TerminalMode::Block,
                    &["inert-fixture-never-executed".to_string()],
                    None,
                    false,
                    Some("retry-fixture"),
                    history,
                    "fixture-token",
                    &[],
                    &[],
                    |_, _, _, _| crate::pty::OwnedPty::from_openpty(Some(false)),
                )
                .expect("real Block pane over inert PTY"),
            );
            let window = mount_native_history_view(&view);
            window.set_child(None::<&gtk::Widget>);
            let chrome = crate::history_notice::build_block_history_notice();
            let query = gtk::SearchEntry::new();
            query.set_text("keep this draft");
            let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
            root.append(&query);
            root.append(&chrome.bar);
            root.append(&view.widget());
            window.set_child(Some(&root));
            let context = gtk::glib::MainContext::default();
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            let map_started = Instant::now();
            while !(query.is_mapped() && query.width() > 0 && view.widget().is_mapped()) {
                assert!(
                    map_started.elapsed() < Duration::from_secs(5),
                    "history fixture did not map"
                );
                for _ in 0..100 {
                    if !context.pending() {
                        break;
                    }
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(query.grab_focus());
            let focus_before = gtk::prelude::RootExt::focus(&window).unwrap();
            let result_cell = Rc::new(RefCell::new(None));
            let result_out = result_cell.clone();
            let weak = Rc::downgrade(&view);
            let bar = chrome.bar.clone();
            let label = chrome.label.clone();
            chrome.retry.connect_clicked(move |_| {
                bar.set_visible(false);
                let result = weak.upgrade().unwrap().retry_history_persistence();
                if let Err(error) = &result {
                    crate::history_notice::reveal_block_history_failure(
                        &bar,
                        &label,
                        &error.to_string(),
                    );
                }
                *result_out.borrow_mut() = Some(result);
            });
            crate::history_notice::reveal_block_history_failure(
                &chrome.bar,
                &chrome.label,
                "history restore failed; original file preserved",
            );
            assert_eq!(
                gtk::prelude::RootExt::focus(&window).as_ref(),
                Some(&focus_before)
            );
            assert!(chrome.bar.is_visible());
            assert!(chrome.label.text().contains("history restore failed"));
            assert!(matches!(
                *view.history_load_outcome.borrow(),
                HistoryLoadOutcome::Failed { .. }
            ));
            if repaired {
                write_native_zone_fixture(&path, &[]);
            }
            let retry_started = Instant::now();
            chrome.retry.emit_clicked();
            let result = result_cell.borrow_mut().take().expect("Retry callback ran");
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            assert_eq!(
                gtk::prelude::RootExt::focus(&window).as_ref(),
                Some(&focus_before)
            );
            assert_eq!(query.text(), "keep this draft");
            assert!(query.is_mapped() && query.width() > 0 && view.widget().is_mapped());
            assert_eq!(chrome.bar.is_visible(), !repaired);
            if !repaired {
                assert!(chrome
                    .label
                    .text()
                    .starts_with("Block history was not saved:"));
                assert!(chrome
                    .label
                    .text()
                    .contains("partial block-history frame header"));
            }
            eprintln!("native history Retry repaired={repaired}: {:?}; mapped pane, draft and focus preserved", retry_started.elapsed());
            if repaired {
                assert!(
                    result.is_ok(),
                    "a repaired empty document can be revalidated: {result:?}"
                );
                assert_eq!(
                    *view.history_load_outcome.borrow(),
                    HistoryLoadOutcome::Loaded
                );
            } else {
                assert!(result.is_err(), "still-damaged history remains refused");
                assert!(matches!(
                    *view.history_load_outcome.borrow(),
                    HistoryLoadOutcome::Failed { .. }
                ));
                assert_eq!(fs::read(&path).unwrap(), [0xff]);
            }
            close_native_history_view(window, view);
            // Drain this isolated fixture's preceding saves without shutting
            // down the shared worker or consuming its diagnostic queue.
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            persistence::enqueue(
                crate::persistence::PersistenceKey::unique_for_path("retry-test-barrier", &path),
                "Retry fixture barrier",
                move || {
                    sender.send(()).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(
                fs::read(&path).unwrap(),
                if repaired { Vec::new() } else { vec![0xff] }
            );
        }
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "anvil-history-{name}-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sample_block(id: u64, cmd: &str) -> BlockData {
        BlockData {
            id,
            prompt: "$ ".into(),
            cmd: cmd.into(),
            cmd_markup: None,
            output: format!("output for {cmd}\n"),
            exit_code: Some(0),
            lifecycle_schema: super::super::blocks::BLOCK_LIFECYCLE_SCHEMA,
            completion_provenance: super::super::CompletionProvenance::ShellReported.into(),
            start_mark_seen: true,
            estimated_height: 2,
            line_count: 1,
            start_time_ms: Some(1_000_u64.saturating_add(id)),
            end_time_ms: Some(2_000_u64.saturating_add(id)),
            duration_ms: Some(1_000),
            cwd: Some("/tmp".into()),
            cols: 80,
            command_exact: false,
            command_truncated: false,
            output_head_dropped: false,
            output_source: None,
            finished_document: None,
        }
    }

    fn read_commands(path: &Path) -> Vec<String> {
        read_history_records(path, false, usize::MAX, UndecodablePolicy::Reject)
            .unwrap()
            .blocks
            .into_iter()
            .map(|block| block.cmd)
            .collect()
    }

    #[test]
    fn scoped_history_preserves_the_configured_directory_and_separates_names() {
        let directory = TestDir::new("scoped-paths");
        let base = directory.path().join("x".repeat(250));
        let first = uuid::Uuid::new_v4();
        let second = uuid::Uuid::new_v4();
        let first_blocks = super::scoped_history_path(&base, first, "blocks").unwrap();
        let paths = HashSet::from([
            first_blocks.clone(),
            super::scoped_history_path(&base, first, "zones").unwrap(),
            super::scoped_history_path(&base, second, "blocks").unwrap(),
            super::scoped_history_path(&base.with_file_name("other.bin"), first, "blocks").unwrap(),
        ]);
        assert_eq!(paths.len(), 4);
        for path in paths {
            assert_eq!(path.parent(), Some(directory.path()));
            assert!(path.file_name().unwrap().len() < 255);
        }
        fs::write(&base, b"old history").unwrap();
        save_history_snapshot(
            &first_blocks,
            &[sample_block(1, "from first pane")],
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();
        assert_eq!(read_commands(&first_blocks), ["from first pane"]);
        assert_eq!(fs::read(&base).unwrap(), b"old history");
    }

    #[test]
    #[ignore = "requires an isolated GTK display"]
    fn reconnect_transfers_unsaved_history_only_to_the_replacement() {
        gtk::init().expect("GTK display");
        let directory = TestDir::new("reconnect-handoff");
        let mut config = crate::config::Config::safe_defaults();
        config.block_history_path = Some(
            directory
                .path()
                .join("history.bin")
                .to_string_lossy()
                .into_owned(),
        );
        let make_view = |session, history| {
            super::TermView::new_with_spawner(
                &config,
                &crate::config::TerminalMode::Block,
                &["inert-fixture-never-executed".to_string()],
                None,
                false,
                Some(session),
                history,
                "fixture-token",
                &[],
                &[],
                |_, _, _, _| crate::pty::OwnedPty::from_openpty(Some(false)),
            )
            .unwrap()
        };

        let previous = make_view("old-shell", Default::default());
        previous
            .block_data
            .borrow_mut()
            .push_back(sample_block(1, "unsaved"));
        previous.reserved_history_block_ids.borrow_mut().insert(2);
        let replacement = make_view("new-shell", previous.history_for_reconnect());
        let unrelated = make_view("new-shell", Default::default());
        assert_eq!(replacement.history_id, previous.history_id);
        assert_ne!(unrelated.history_id, replacement.history_id);
        assert_eq!(replacement.block_data.borrow()[0].cmd, "unsaved");
        assert!(replacement.reserved_history_block_ids.borrow().contains(&2));
        assert!(unrelated.block_data.borrow().is_empty());
        assert!(Arc::ptr_eq(
            &replacement.history_baselines,
            &previous.history_baselines
        ));
        assert!(Arc::ptr_eq(
            &replacement.history_explicit_replace_pending,
            &previous.history_explicit_replace_pending
        ));

        let target = super::configured_history_target(
            config.block_history_path.as_deref(),
            config.block_history_compress,
            previous.history_id,
        )
        .unwrap();
        previous.retire_history_after_reconnect();
        drop(previous);
        let (finished, done) = std::sync::mpsc::sync_channel(1);
        persistence::enqueue(
            persistence::PersistenceKey::unique_for_path("handoff-test", &target.path),
            "Wait for preceding fixture saves",
            move || finished.send(()).map_err(io::Error::other),
        )
        .unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            !target.path.exists(),
            "the old view must give up its final write"
        );
    }

    #[test]
    fn push_bounded_back_keeps_only_recent_items() {
        let mut items = VecDeque::new();
        for item in 0..5 {
            push_bounded_back(&mut items, item, 3);
        }
        assert_eq!(items.into_iter().collect::<Vec<_>>(), vec![2, 3, 4]);
    }

    #[test]
    fn push_bounded_back_honors_zero_limit() {
        let mut items = VecDeque::new();
        push_bounded_back(&mut items, 1, 0);
        assert!(items.is_empty());
    }

    #[test]
    fn retained_history_budget_keeps_newest_complete_records() {
        let dir = TestDir::new("retained-budget");
        let history = dir.path().join("history.bin");
        let mut blocks = vec![
            sample_block(1, "oldest"),
            sample_block(2, "middle"),
            sample_block(3, "newest"),
        ];
        blocks[0].output = "a".repeat(2048);
        blocks[1].output = "b".repeat(1024);
        blocks[2].output = "c".repeat(512);
        save_history_snapshot(&history, &blocks, false, Some(HistoryRevision::Missing)).unwrap();

        let newest_two_budget = blocks[1]
            .estimated_restored_retained_bytes()
            .saturating_add(blocks[2].estimated_restored_retained_bytes());
        let exact = read_history_records_with_retained_budget(
            &history,
            false,
            100,
            UndecodablePolicy::Reject,
            Some(newest_two_budget),
        )
        .unwrap();
        assert_eq!(
            exact
                .blocks
                .iter()
                .map(|block| block.id)
                .collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(!exact.fully_retained);
        assert_eq!(exact.seen_ids, Some(HashSet::from([1, 2, 3])));

        let over = read_history_records_with_retained_budget(
            &history,
            false,
            100,
            UndecodablePolicy::Reject,
            Some(newest_two_budget - 1),
        )
        .unwrap();
        assert_eq!(
            over.blocks.iter().map(|block| block.id).collect::<Vec<_>>(),
            [3]
        );

        let tiny = read_history_records_with_retained_budget(
            &history,
            false,
            100,
            UndecodablePolicy::Reject,
            Some(0),
        )
        .unwrap();
        assert!(tiny.blocks.is_empty());
        assert_eq!(tiny.retained_estimated_bytes, 0);
        assert!(!tiny.fully_retained);
        assert_eq!(tiny.seen_ids, Some(HashSet::from([1, 2, 3])));
    }

    #[test]
    fn retained_history_budget_refuses_one_oversize_row_then_accepts_newer_small_rows() {
        let dir = TestDir::new("retained-single-row-budget");
        let history = dir.path().join("history.bin");
        let mut large = sample_block(2, "large");
        large.output = "x".repeat(1024);
        let small = sample_block(3, "small");
        let budget = small.estimated_restored_retained_bytes();
        assert!(large.estimated_restored_retained_bytes() > budget);
        for blocks in [
            vec![large.clone()],
            vec![sample_block(1, "older"), large.clone()],
            vec![sample_block(1, "older"), large.clone(), small.clone()],
        ] {
            save_history_snapshot(&history, &blocks, false, None).unwrap();
            let loaded = read_history_records_with_retained_budget(
                &history,
                false,
                100,
                UndecodablePolicy::Reject,
                Some(budget),
            )
            .unwrap();
            assert!(loaded.retained_estimated_bytes <= budget);
            assert!(!loaded.fully_retained);
            assert_eq!(
                loaded.seen_ids,
                Some(blocks.iter().map(|block| block.id).collect())
            );
            if blocks.last().unwrap().id == 3 {
                assert_eq!(
                    loaded
                        .blocks
                        .iter()
                        .map(|block| block.id)
                        .collect::<Vec<_>>(),
                    [3]
                );
                assert_eq!(loaded.retained_estimated_bytes, budget);
            } else {
                assert!(loaded.blocks.is_empty());
                assert_eq!(loaded.retained_estimated_bytes, 0);
            }
            // Each next fixture is a fresh authoritative file, not a stale merge.
            fs::remove_file(&history).unwrap();
        }
    }

    #[test]
    fn zstd_decoder_refuses_excessive_internal_window() {
        // Empty raw block, no content size, advertised 128 MiB window. The
        // nine input bytes must not reserve an unbounded decoder workspace.
        let frame = [0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x88, 0x01, 0x00, 0x00];
        assert!(decode_record(&frame, true, 16).is_err());
        let normal = zstd::encode_all(&b"hello"[..], 1).unwrap();
        assert_eq!(decode_record(&normal, true, 16).unwrap(), b"hello");
    }

    #[test]
    fn revalidation_preserves_repaired_records_without_bypassing_later_clear() {
        let dir = TestDir::new("retry-repaired-history");
        let path = dir.path().join("history.bin");
        fs::write(&path, [0xff]).unwrap();
        assert!(read_history_records_reserved(&path, false, 100).is_err());
        // Simulate repairing the previously unreadable file with valid history.
        fs::remove_file(&path).unwrap();
        save_history_snapshot(
            &path,
            &[sample_block(40, "recovered")],
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();
        let (loaded, _reservation) = read_history_records_reserved(&path, false, 100).unwrap();
        let initial_revision = loaded.revision;
        assert!(loaded.fully_decoded && loaded.fully_retained);
        let baselines = Mutex::new(HashMap::new());
        let reserved = RefCell::new(HashSet::new());
        record_revalidated_history(&baselines, &reserved, path.clone(), loaded);
        let target = HistoryTarget {
            path: path.clone(),
            compress: false,
        };
        let pending = Mutex::new(VecDeque::new());
        execute_history_saves(
            &baselines,
            &pending,
            &[sample_block(60, "live")],
            plan_history_saves(&VecDeque::new(), Some(target.clone())),
        )
        .unwrap();
        let saved = read_history_records(&path, false, 100, UndecodablePolicy::Reject).unwrap();
        assert_eq!(
            saved
                .blocks
                .iter()
                .map(|block| block.id)
                .collect::<Vec<_>>(),
            [40, 60]
        );
        assert!(reserved.borrow().contains(&40));
        assert_eq!(
            baseline_observation(&baselines.lock().unwrap(), &path).0,
            None
        );
        // A genuine complete initial load still has exact-revision authority.
        assert_ne!(initial_revision, saved.revision);
        let authoritative = save_history_snapshot_with_intent(
            &path,
            &[sample_block(60, "live")],
            false,
            SaveIntent::Revision {
                expected_revision: Some(saved.revision),
                observed_clear_tombstone: saved.clear_tombstone,
            },
        )
        .unwrap();
        assert!(authoritative.authoritative);
        assert_eq!(
            read_history_records(&path, false, 100, UndecodablePolicy::Reject)
                .unwrap()
                .blocks
                .len(),
            1
        );
        // A different pane's explicit Clear must continue to reject the stale
        // revalidated snapshot instead of resurrecting either record.
        save_history_snapshot_with_intent(&path, &[], false, SaveIntent::ExplicitReplace).unwrap();
        let cleared = fs::read(&path).unwrap();
        assert!(execute_history_saves(
            &baselines,
            &pending,
            &[sample_block(60, "live")],
            plan_history_saves(&VecDeque::new(), Some(target))
        )
        .is_err());
        assert_eq!(fs::read(&path).unwrap(), cleared);
    }

    #[test]
    fn failed_load_retry_records_observation_without_installing_deletion_authority() {
        let source = include_str!("history.rs");
        let method = source
            .split("fn revalidate_failed_history_load(")
            .nth(1)
            .unwrap()
            .split("/// Save block history")
            .next()
            .unwrap();
        assert!(method.contains("record_revalidated_history("));
        assert!(!method.contains("(fully_decoded && fully_retained).then_some(revision)"));
        let initial = source.split("pub fn load_history(").nth(1).unwrap();
        assert!(initial.contains("(fully_decoded && fully_retained).then_some(revision)"));
    }

    #[test]
    fn reserved_load_charges_exact_retained_bytes_against_the_budget() {
        let dir = TestDir::new("reserved-load-charge");
        let history = dir.path().join("history.bin");
        let blocks = vec![sample_block(1, "first"), sample_block(2, "second")];
        save_history_snapshot(&history, &blocks, false, Some(HistoryRevision::Missing)).unwrap();
        let expected: usize = blocks
            .iter()
            .map(|block| block.estimated_restored_retained_bytes())
            .sum();

        let (loaded, reservation) = read_history_records_reserved(&history, false, 100).unwrap();

        assert_eq!(loaded.blocks.len(), blocks.len());
        assert!(loaded.fully_retained);
        assert_eq!(loaded.retained_estimated_bytes, expected);
        assert_eq!(reservation.estimated_bytes(), expected);
        assert!(expected <= super::super::MAX_COMPLETED_BLOCK_RETAINED_BYTES);
    }

    #[test]
    fn count_limited_load_revokes_ordinary_deletion_authority_and_tracks_all_ids() {
        let dir = TestDir::new("count-partial-authority");
        let history = dir.path().join("history.bin");
        let blocks = vec![
            sample_block(u64::MAX, "old-high-id"),
            sample_block(2, "new-low-id"),
        ];
        save_history_snapshot(&history, &blocks, false, Some(HistoryRevision::Missing)).unwrap();

        let loaded = read_history_records_with_retained_budget(
            &history,
            false,
            1,
            UndecodablePolicy::Reject,
            Some(usize::MAX),
        )
        .unwrap();
        assert_eq!(loaded.blocks.front().map(|block| block.id), Some(2));
        assert!(loaded.fully_decoded);
        assert!(!loaded.fully_retained);
        assert_eq!(loaded.seen_ids, Some(HashSet::from([2, u64::MAX])));
    }

    #[test]
    fn ui_scan_keeps_newest_duplicate_id_and_revokes_deletion_authority() {
        let dir = TestDir::new("duplicate-id-runtime");
        let history = dir.path().join("history.bin");
        let blocks = vec![
            sample_block(5, "old-process-value"),
            sample_block(5, "new-process-value"),
            sample_block(6, "unique"),
        ];
        save_history_snapshot(&history, &blocks, false, Some(HistoryRevision::Missing)).unwrap();

        let loaded = read_history_records_with_retained_budget(
            &history,
            false,
            usize::MAX,
            UndecodablePolicy::Reject,
            None,
        )
        .unwrap();
        assert_eq!(
            loaded
                .blocks
                .iter()
                .map(|block| block.cmd.as_str())
                .collect::<Vec<_>>(),
            ["new-process-value", "unique"]
        );
        assert!(loaded.fully_decoded);
        assert!(!loaded.fully_retained);
        assert_eq!(loaded.seen_ids, Some(HashSet::from([5, 6])));

        // The strict writer reread has no UI reservation collection cost or
        // global registration side effect; save-time merge remains recoverable.
        let strict =
            read_history_records(&history, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(strict.seen_ids, None);
        assert_eq!(strict.blocks.len(), 3);
    }

    #[test]
    fn explicit_clear_replaces_history_after_a_partial_load() {
        let dir = TestDir::new("partial-explicit-clear");
        let history = dir.path().join("history.bin");
        let blocks = vec![sample_block(1, "old"), sample_block(2, "new")];
        let initial =
            save_history_snapshot(&history, &blocks, false, Some(HistoryRevision::Missing))
                .unwrap();

        let partial = read_history_records_with_retained_budget(
            &history,
            false,
            1,
            UndecodablePolicy::Reject,
            Some(usize::MAX),
        )
        .unwrap();
        assert!(!partial.fully_retained);

        // Without revision authority an empty ordinary snapshot is merge-only
        // and cannot erase records the pane did not retain.
        let ordinary = save_history_snapshot(&history, &[], false, None).unwrap();
        assert!(!ordinary.authoritative);
        assert_eq!(read_commands(&history), ["old", "new"]);

        let explicit =
            save_history_snapshot_with_intent(&history, &[], false, SaveIntent::ExplicitReplace)
                .unwrap();
        assert!(explicit.authoritative);
        assert!(read_commands(&history).is_empty());

        let mut stale_snapshot = blocks.clone();
        stale_snapshot.push(sample_block(7, "new-in-stale-pane"));
        let stale = save_history_snapshot_with_intent(
            &history,
            &stale_snapshot,
            false,
            SaveIntent::Revision {
                expected_revision: Some(initial.revision),
                observed_clear_tombstone: None,
            },
        )
        .unwrap_err();
        assert_eq!(stale.kind(), io::ErrorKind::PermissionDenied);
        assert!(read_commands(&history).is_empty());
        assert_eq!(
            save_history_snapshot_with_intent(
                &history,
                &stale_snapshot,
                false,
                SaveIntent::Revision {
                    expected_revision: Some(initial.revision),
                    observed_clear_tombstone: None,
                },
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );

        // A pane which loaded after Clear observes the marker and may append
        // genuinely new work without weakening the deletion barrier.
        let fresh = sample_block(3, "after-clear");
        let fresh_outcome = save_history_snapshot_with_intent(
            &history,
            std::slice::from_ref(&fresh),
            false,
            SaveIntent::Revision {
                expected_revision: Some(explicit.revision),
                observed_clear_tombstone: explicit.clear_tombstone,
            },
        )
        .unwrap();
        assert_eq!(read_commands(&history), ["after-clear"]);
        assert_eq!(fresh_outcome.clear_tombstone, explicit.clear_tombstone);

        // A fresh save does not erase the barrier or make an ancient pane
        // current by accident.
        assert_eq!(
            save_history_snapshot_with_intent(
                &history,
                &stale_snapshot,
                false,
                SaveIntent::Revision {
                    expected_revision: Some(initial.revision),
                    observed_clear_tombstone: None,
                },
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );

        let second_clear =
            save_history_snapshot_with_intent(&history, &[], false, SaveIntent::ExplicitReplace)
                .unwrap();
        assert_ne!(second_clear.clear_tombstone, explicit.clear_tombstone);
        assert_eq!(
            save_history_snapshot_with_intent(
                &history,
                std::slice::from_ref(&fresh),
                false,
                SaveIntent::Revision {
                    expected_revision: Some(fresh_outcome.revision),
                    observed_clear_tombstone: explicit.clear_tombstone,
                },
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(read_commands(&history).is_empty());
    }

    #[test]
    fn clear_tombstone_survives_compressed_history_round_trip() {
        let dir = TestDir::new("compressed-clear-tombstone");
        let history = dir.path().join("history.bin");
        let cleared =
            save_history_snapshot_with_intent(&history, &[], true, SaveIntent::ExplicitReplace)
                .unwrap();
        let block = sample_block(8, "after compressed clear");
        save_history_snapshot_with_intent(
            &history,
            std::slice::from_ref(&block),
            true,
            SaveIntent::Revision {
                expected_revision: Some(cleared.revision),
                observed_clear_tombstone: cleared.clear_tombstone,
            },
        )
        .unwrap();
        let loaded =
            read_history_records(&history, true, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(loaded.clear_tombstone, cleared.clear_tombstone);
        assert_eq!(loaded.blocks.front().map(|block| block.id), Some(8));
    }

    #[test]
    fn clear_tombstone_has_an_exact_bounded_frame_cost() {
        let token = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
        let encoded = encode_clear_tombstone(token);
        assert_eq!(decode_clear_tombstone(&encoded), Some(token));
        assert_eq!(encoded.len() + 4, CLEAR_TOMBSTONE_FRAME_BYTES);
        assert_eq!(decode_clear_tombstone(&encoded[..encoded.len() - 1]), None);
    }

    #[test]
    fn record_frame_limit_reserves_the_tombstone_slot_and_keeps_newest() {
        let blocks = vec![
            sample_block(1, "oldest"),
            sample_block(2, "middle"),
            sample_block(3, "newest"),
        ];
        let frames = encode_history_frames_bounded(
            &blocks,
            false,
            usize::MAX,
            usize::MAX,
            2,
            usize::MAX,
            usize::MAX,
        )
        .unwrap();
        let ids = frames
            .iter()
            .map(|frame| decode_block_record(frame, false).unwrap().0.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, [2, 3]);
    }

    #[test]
    fn history_decode_has_frame_and_wall_clock_budgets() {
        assert!(validate_history_progress(
            MAX_HISTORY_FRAMES - 1,
            MAX_HISTORY_DECODE_DURATION,
            true
        )
        .is_ok());
        assert_eq!(
            validate_history_progress(MAX_HISTORY_FRAMES, Duration::ZERO, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            validate_history_progress(
                0,
                MAX_HISTORY_DECODE_DURATION + Duration::from_nanos(1),
                false
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn expands_only_home_slash_prefix() {
        let home = Path::new("/home/tester");
        assert_eq!(
            expand_home_prefix_with("~/.local/share/anvil/history", Some(home)),
            home.join(".local/share/anvil/history")
        );
        assert_eq!(expand_home_prefix_with("~", Some(home)), PathBuf::from("~"));
        assert_eq!(
            expand_home_prefix_with("~other/history", Some(home)),
            PathBuf::from("~other/history")
        );
        assert_eq!(
            expand_home_prefix_with("cache/~/history", Some(home)),
            PathBuf::from("cache/~/history")
        );
    }

    #[test]
    fn atomic_write_creates_parent_directories_and_replaces_file() {
        let dir = TestDir::new("replace");
        let target = dir.path().join("nested/deeper/history.bin");
        atomic_write(&target, |file| {
            use std::io::Write as _;
            file.write_all(b"first")
        })
        .unwrap();
        atomic_write(&target, |file| {
            use std::io::Write as _;
            file.write_all(b"second")
        })
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
    }

    #[test]
    fn atomic_write_rejects_final_parent_symlink() {
        let dir = TestDir::new("parent-symlink");
        let real_parent = dir.path().join("real");
        let linked_parent = dir.path().join("linked");
        fs::create_dir(&real_parent).unwrap();
        symlink(&real_parent, &linked_parent).unwrap();

        let error = atomic_write(&linked_parent.join("history.bin"), |file| {
            use std::io::Write as _;
            file.write_all(b"must-not-land")
        })
        .unwrap_err();
        assert!(matches!(
            error.raw_os_error(),
            Some(code) if code == nix::libc::ELOOP || code == nix::libc::ENOTDIR
        ));
        assert!(!real_parent.join("history.bin").exists());
    }

    #[test]
    fn atomic_temp_descriptor_is_close_on_exec() {
        let dir = TestDir::new("temp-cloexec");
        let target = dir.path().join("history.bin");
        atomic_write(&target, |file| {
            // SAFETY: F_GETFD only inspects the live descriptor.
            let flags = unsafe { nix::libc::fcntl(file.as_raw_fd(), nix::libc::F_GETFD) };
            assert!(flags >= 0);
            assert_ne!(flags & nix::libc::FD_CLOEXEC, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn failed_atomic_write_preserves_previous_file_and_cleans_temp() {
        let dir = TestDir::new("failure");
        let target = dir.path().join("history.bin");
        fs::write(&target, b"last-good").unwrap();

        let error = atomic_write(&target, |file| {
            use std::io::Write as _;
            file.write_all(b"partial")?;
            Err(io::Error::other("simulated encoder failure"))
        })
        .unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(fs::read(&target).unwrap(), b"last-good");
        let entries = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(entries, vec![target.file_name().unwrap()]);
    }

    #[test]
    fn compressed_record_decode_enforces_output_limit() {
        let compressed = zstd::encode_all(&b"0123456789abcdef"[..], 1).unwrap();
        let error = decode_record(&compressed, true, 8).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn styled_history_preserves_the_document_and_legacy_plain_record() {
        let document = jterm_core::screen_replay::FinishedDocument::capture(
            "  \x1b[32m中\x1b[0m\t\x1b]8;;https://example.test/\x07label\x1b]8;;\x07\r\n\r\n",
            (83, 27),
        )
        .unwrap();
        assert_eq!(document.archive.text, "  中\tlabel\n");
        let mut block = sample_block(9, "printf");
        block.output = document.archive.text.clone();
        block.finished_document = Some(Arc::new(document.clone()));
        block.output_head_dropped = true;

        for compressed in [false, true] {
            let frames = encode_history_frames_bounded(
                std::slice::from_ref(&block),
                compressed,
                usize::MAX,
                usize::MAX,
                usize::MAX,
                usize::MAX,
                usize::MAX,
            )
            .unwrap();
            let [frame] = frames.as_slice() else {
                panic!("expected one record");
            };
            let (restored, decoded_len) = decode_block_record(frame, compressed).unwrap();
            assert_eq!(restored.output, block.output);
            assert_eq!(restored.finished_document.as_deref(), Some(&document));
            assert!(restored.output_head_dropped);

            let bytes = if compressed {
                decode_record(frame, true, super::MAX_DECODED_RECORD_BYTES).unwrap()
            } else {
                frame.clone()
            };
            assert_eq!(decoded_len, bytes.len());
            let legacy = super::decode_rkyv_body(&bytes).expect("legacy reader's body");
            assert_eq!(legacy.output, block.output);
            assert_eq!(legacy.exit_code, block.exit_code);
            assert!(legacy.finished_document.is_none());
        }
    }

    #[test]
    fn history_keeps_output_head_dropped_and_reads_the_schema_before_it() {
        let mut block = sample_block(9, "cargo build");
        block.output_head_dropped = true;
        let raw = rkyv::to_bytes::<rkyv::rancor::Error>(&block).unwrap();
        let (decoded, _) = decode_block_record(raw.as_slice(), false).unwrap();
        assert!(decoded.output_head_dropped);

        let legacy = super::LegacyBlockDataV3 {
            id: 10,
            prompt: "$ ".into(),
            cmd: "make".into(),
            cmd_markup: None,
            output: "built".into(),
            exit_code: Some(2),
            lifecycle_schema: super::super::blocks::BLOCK_LIFECYCLE_SCHEMA_V3,
            completion_provenance: super::super::CompletionProvenanceWire::Unknown,
            start_mark_seen: true,
            estimated_height: 20,
            line_count: 1,
            start_time_ms: Some(1),
            end_time_ms: Some(3),
            duration_ms: Some(2),
            cwd: Some("/tmp".into()),
            cols: 80,
            command_exact: true,
            command_truncated: false,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert_eq!(decoded.cmd, "make");
        assert_eq!(decoded.exit_code, Some(2));
        assert!(decoded.command_exact);
        assert_eq!(decoded.cols, 80);
        assert!(!decoded.output_head_dropped);
        assert_eq!(
            decoded.lifecycle_schema,
            super::super::blocks::BLOCK_LIFECYCLE_SCHEMA
        );
    }

    #[test]
    fn decoder_accepts_pre_lifecycle_option_status_frames() {
        let legacy = super::LegacyBlockDataV2 {
            id: 2,
            prompt: "$ ".into(),
            cmd: "maybe".into(),
            cmd_markup: None,
            output: "output".into(),
            exit_code: None,
            estimated_height: 2,
            line_count: 1,
            start_time_ms: Some(1),
            end_time_ms: Some(2),
            duration_ms: Some(1),
            cwd: Some("/tmp".into()),
            cols: 80,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert_eq!(decoded.cmd, "maybe");
        assert_eq!(decoded.exit_code, None);
        assert_eq!(
            decoded.completion_provenance,
            super::super::CompletionProvenanceWire::Unknown
        );
        assert!(!decoded.start_mark_seen);
    }

    #[test]
    fn pre_lifecycle_background_fields_are_normalized() {
        let legacy = super::LegacyBlockDataV2 {
            id: 6,
            prompt: "forged prompt".into(),
            cmd: String::new(),
            cmd_markup: None,
            output: "background".into(),
            exit_code: Some(9),
            estimated_height: 1,
            line_count: 1,
            start_time_ms: Some(1),
            end_time_ms: Some(2),
            duration_ms: Some(1),
            cwd: None,
            cols: 80,
        };
        let encoded = rkyv::to_bytes::<rkyv::rancor::Error>(&legacy).unwrap();
        let (decoded, _) = decode_block_record(encoded.as_slice(), false).unwrap();
        assert!(decoded.is_background());
        assert_eq!(decoded.exit_code, None);
        assert_eq!(decoded.start_time_ms, None);
        assert_eq!(decoded.end_time_ms, None);
        assert_eq!(decoded.duration_ms, None);
        assert_eq!(
            decoded.completion_provenance,
            super::super::CompletionProvenanceWire::Unknown
        );
        assert!(!decoded.start_mark_seen);
    }

    #[test]
    fn history_reader_rejects_symlink_without_touching_target() {
        let dir = TestDir::new("history-symlink");
        let victim = dir.path().join("victim");
        let history = dir.path().join("history.bin");
        fs::write(&victim, b"not history").unwrap();
        symlink(&victim, &history).unwrap();

        let error = read_history_records(&history, false, 10, UndecodablePolicy::Reject)
            .err()
            .expect("history symlink must be rejected");
        assert!(matches!(
            error.raw_os_error(),
            Some(code) if code == nix::libc::ELOOP
        ));
        assert_eq!(fs::read(&victim).unwrap(), b"not history");
    }

    #[test]
    fn history_reader_rejects_fifo_without_blocking() {
        let dir = TestDir::new("history-fifo");
        let history = dir.path().join("history.fifo");
        let history_c = CString::new(history.as_os_str().as_bytes()).unwrap();
        // SAFETY: the CString is NUL-terminated and points to a valid path for
        // the duration of this call.
        assert_eq!(unsafe { nix::libc::mkfifo(history_c.as_ptr(), 0o600) }, 0);

        let error = read_history_records(&history, false, 10, UndecodablePolicy::Reject)
            .err()
            .expect("history FIFO must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn history_reader_rejects_multiply_linked_file() {
        let dir = TestDir::new("history-hardlink");
        let history = dir.path().join("history.bin");
        let alias = dir.path().join("alias.bin");
        fs::write(&history, []).unwrap();
        fs::hard_link(&history, &alias).unwrap();

        let error = read_history_records(&history, false, 10, UndecodablePolicy::Reject)
            .err()
            .expect("multiply linked history must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn history_reader_rejects_file_over_total_limit_before_scanning() {
        let dir = TestDir::new("history-oversize");
        let history = dir.path().join("history.bin");
        let file = fs::File::create(&history).unwrap();
        file.set_len(MAX_HISTORY_FILE_BYTES as u64 + 1).unwrap();

        let error = read_history_records(&history, false, 10, UndecodablePolicy::Reject)
            .err()
            .expect("oversized history must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn clean_eof_is_valid_but_partial_header_is_corruption() {
        let dir = TestDir::new("history-eof");
        let history = dir.path().join("history.bin");
        fs::write(&history, []).unwrap();
        let empty = read_history_records(&history, false, 10, UndecodablePolicy::Reject).unwrap();
        assert_eq!(empty.total_loaded, 0);

        fs::write(&history, [1, 0]).unwrap();
        let error = read_history_records(&history, false, 10, UndecodablePolicy::Reject)
            .err()
            .expect("partial header must be reported");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("partial"));
    }

    #[test]
    fn save_refuses_to_replace_partial_existing_history() {
        let dir = TestDir::new("history-preserve-corrupt");
        let history = dir.path().join("history.bin");
        let corrupt = [8, 0, 0, 0, 1, 2, 3];
        fs::write(&history, corrupt).unwrap();

        let error = save_history_snapshot(
            &history,
            &[sample_block(1, "new")],
            false,
            Some(HistoryRevision::Missing),
        )
        .expect_err("partial existing history must block replacement");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&history).unwrap(), corrupt);
    }

    #[test]
    fn writer_budget_keeps_newest_complete_frames_in_original_order() {
        let blocks = vec![
            sample_block(1, "oldest"),
            sample_block(2, "middle"),
            sample_block(3, "newest"),
        ];
        let all = encode_history_frames_bounded(
            &blocks,
            false,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            usize::MAX,
        )
        .unwrap();
        let newest_two_budget = 8 + all[1].len() + all[2].len();
        let kept = encode_history_frames_bounded(
            &blocks,
            false,
            usize::MAX,
            usize::MAX,
            usize::MAX,
            newest_two_budget,
            usize::MAX,
        )
        .unwrap();
        let commands = kept
            .iter()
            .map(|frame| decode_block_record(frame, false).unwrap().0.cmd)
            .collect::<Vec<_>>();
        assert_eq!(commands, ["middle", "newest"]);
        assert!(kept.iter().all(|frame| frame.len() <= u32::MAX as usize));
    }

    #[test]
    fn concurrent_stale_writers_merge_without_losing_new_records() {
        let dir = TestDir::new("history-stale-writers");
        let history = dir.path().join("history.bin");
        let original = sample_block(1, "original");
        let initial = save_history_snapshot(
            &history,
            std::slice::from_ref(&original),
            false,
            Some(HistoryRevision::Missing),
        )
        .unwrap();
        assert!(initial.authoritative);

        let barrier = Arc::new(Barrier::new(3));
        let spawn_writer = |new_block: BlockData| {
            let barrier = Arc::clone(&barrier);
            let history = history.clone();
            let original = original.clone();
            thread::spawn(move || {
                let stale_snapshot = [original, new_block];
                barrier.wait();
                save_history_snapshot(&history, &stale_snapshot, false, Some(initial.revision))
                    .unwrap()
            })
        };
        let first = spawn_writer(sample_block(2, "from-first-pane"));
        let second = spawn_writer(sample_block(3, "from-second-pane"));
        barrier.wait();
        let first_outcome = first.join().unwrap();
        let second_outcome = second.join().unwrap();
        assert_ne!(first_outcome.authoritative, second_outcome.authoritative);

        let commands = read_commands(&history);
        assert_eq!(commands.first().map(String::as_str), Some("original"));
        assert_eq!(commands.len(), 3);
        assert!(commands.iter().any(|command| command == "from-first-pane"));
        assert!(commands.iter().any(|command| command == "from-second-pane"));
    }

    #[test]
    fn history_directory_lock_is_bounded_and_survives_lock_entry_replacement() {
        let dir = TestDir::new("history-lock-replacement");
        let history = dir.path().join("history.bin");
        let guard = HistoryFileLock::acquire(&history).unwrap();
        let lock = dir.path().join(lock_file_name(&history).unwrap());
        fs::rename(&lock, dir.path().join("retired.lock")).unwrap();

        let contender_path = history.clone();
        let started = Instant::now();
        let error = thread::spawn(move || {
            HistoryFileLock::acquire(&contender_path)
                .err()
                .expect("contender must time out")
        })
        .join()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(400));
        assert!(started.elapsed() < Duration::from_secs(2));

        drop(guard);
        assert!(HistoryFileLock::acquire(&history).is_ok());
    }

    #[test]
    fn nonsticky_writable_history_parent_is_rejected_before_creating_files() {
        let dir = TestDir::new("history-shared-parent");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        let history = dir.path().join("history.bin");

        assert!(HistoryFileLock::acquire(&history).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn history_baselines_move_with_the_owner_and_remain_path_keyed() {
        let baselines = Mutex::new(HashMap::new());
        let first = PathBuf::from("/tmp/anvil-history-first");
        let second = PathBuf::from("/tmp/anvil-history-second");
        replace_history_baseline(
            &baselines,
            first.clone(),
            Some(HistoryRevision::Missing),
            Some(11),
        );
        // A partial second load retains its tombstone observation without
        // receiving deletion authority, and does not retire the first path.
        replace_history_baseline(&baselines, second.clone(), None, Some(22));

        // Moving the owning value cannot change lookup identity; no address is
        // present in either the state or its key.
        let moved = Mutex::new(baselines.into_inner().unwrap());
        assert_eq!(
            baseline_observation(&moved.lock().unwrap(), &first),
            (Some(HistoryRevision::Missing), Some(11))
        );
        assert_eq!(
            baseline_observation(&moved.lock().unwrap(), &second),
            (None, Some(22))
        );
        assert_eq!(
            baseline_observation(&moved.lock().unwrap(), Path::new("/tmp/unobserved")),
            (None, None)
        );
    }

    #[test]
    fn pending_clear_target_is_first_and_only_matching_success_consumes_it() {
        let original = HistoryTarget {
            path: PathBuf::from("/tmp/original-history"),
            compress: false,
        };
        let configured = HistoryTarget {
            path: PathBuf::from("/tmp/new-history"),
            compress: true,
        };
        let pending = Mutex::new(VecDeque::from([original.clone()]));
        let saves = plan_history_saves(&pending.lock().unwrap(), Some(configured.clone()));
        assert_eq!(
            saves,
            [
                super::PlannedHistorySave {
                    target: original.clone(),
                    explicit_replace: true,
                },
                super::PlannedHistorySave {
                    target: configured.clone(),
                    explicit_replace: false,
                },
            ]
        );
        assert!(!consume_succeeded_pending(&pending, &configured));
        assert_eq!(pending.lock().unwrap().front(), Some(&original));
        assert!(consume_succeeded_pending(&pending, &original));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[test]
    fn failed_clears_queue_targets_and_consume_only_each_successful_prefix() {
        let dir = TestDir::new("bound-clear-queue");
        let original = HistoryTarget {
            path: dir.path().join("original/history.bin"),
            compress: false,
        };
        let configured = HistoryTarget {
            path: dir.path().join("configured/history.bin"),
            compress: true,
        };
        save_history_snapshot(
            &configured.path,
            &[sample_block(9, "must-survive")],
            true,
            Some(HistoryRevision::Missing),
        )
        .unwrap();

        let pending = Mutex::new(VecDeque::new());
        enqueue_pending_clear(&pending, Some(original.clone()));
        enqueue_pending_clear(&pending, Some(original.clone()));
        enqueue_pending_clear(&pending, Some(configured.clone()));
        assert_eq!(
            pending.lock().unwrap().iter().cloned().collect::<Vec<_>>(),
            [original.clone(), configured.clone()]
        );
        let baselines = Mutex::new(HashMap::new());
        let guard = HistoryFileLock::acquire(&original.path).unwrap();
        let first_attempt = plan_history_saves(&pending.lock().unwrap(), Some(configured.clone()));
        assert!(first_attempt.iter().all(|save| save.explicit_replace));
        let error = execute_history_saves(&baselines, &pending, &[], first_attempt).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            pending.lock().unwrap().iter().cloned().collect::<Vec<_>>(),
            [original.clone(), configured.clone()]
        );
        assert!(baselines.lock().unwrap().is_empty());
        drop(guard);

        // A Drop/Undo retry executes A successfully, then stops at B. Only A
        // is consumed; the failed target and every later target stay queued.
        let configured_guard = HistoryFileLock::acquire(&configured.path).unwrap();
        let retry = plan_history_saves(&pending.lock().unwrap(), Some(configured.clone()));
        let error = execute_history_saves(&baselines, &pending, &[], retry).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(pending.lock().unwrap().front(), Some(&configured));
        assert_eq!(pending.lock().unwrap().len(), 1);
        let cleared =
            read_history_records(&original.path, false, usize::MAX, UndecodablePolicy::Reject)
                .unwrap();
        assert!(cleared.clear_tombstone.is_some());
        assert!(cleared.blocks.is_empty());
        let not_yet_cleared = read_history_records(
            &configured.path,
            true,
            usize::MAX,
            UndecodablePolicy::Reject,
        )
        .unwrap();
        assert_eq!(not_yet_cleared.clear_tombstone, None);
        assert_eq!(
            not_yet_cleared.blocks.front().map(|block| block.id),
            Some(9)
        );
        drop(configured_guard);

        let final_retry = plan_history_saves(&pending.lock().unwrap(), Some(configured.clone()));
        execute_history_saves(&baselines, &pending, &[], final_retry).unwrap();
        assert!(pending.lock().unwrap().is_empty());
        let also_cleared = read_history_records(
            &configured.path,
            true,
            usize::MAX,
            UndecodablePolicy::Reject,
        )
        .unwrap();
        assert!(also_cleared.clear_tombstone.is_some());
        assert!(also_cleared.blocks.is_empty());
    }

    #[test]
    fn pending_clear_keeps_original_codec_before_same_path_codec_flip() {
        let dir = TestDir::new("bound-clear-codec");
        let original = HistoryTarget {
            path: dir.path().join("history.bin"),
            compress: false,
        };
        let configured = HistoryTarget {
            path: original.path.clone(),
            compress: true,
        };
        let pending = Mutex::new(VecDeque::from([original]));
        let baselines = Mutex::new(HashMap::new());
        let saves = plan_history_saves(&pending.lock().unwrap(), Some(configured.clone()));
        assert_eq!(saves.len(), 2);
        execute_history_saves(
            &baselines,
            &pending,
            &[sample_block(4, "after-clear")],
            saves,
        )
        .unwrap();
        assert!(pending.lock().unwrap().is_empty());
        let loaded = read_history_records(
            &configured.path,
            true,
            usize::MAX,
            UndecodablePolicy::Reject,
        )
        .unwrap();
        assert!(loaded.clear_tombstone.is_some());
        assert_eq!(loaded.blocks.front().map(|block| block.id), Some(4));
    }

    #[test]
    fn reservation_reload_replaces_the_bounded_per_pane_set() {
        let reserved = RefCell::new(HashSet::from([7, 8, 9]));
        replace_reserved_history_ids(&reserved, HashSet::from([1, 2, u64::MAX]));
        assert_eq!(*reserved.borrow(), HashSet::from([1, 2, u64::MAX]));
        replace_reserved_history_ids(&reserved, HashSet::from([3]));
        assert_eq!(*reserved.borrow(), HashSet::from([3]));
        assert!(reserved.borrow().len() <= MAX_HISTORY_FRAMES);
    }

    #[test]
    fn clear_tombstone_discards_prefix_ids_from_the_logical_scan() {
        let dir = TestDir::new("tombstone-id-prefix");
        let history = dir.path().join("history.bin");
        let encode_one = |block: BlockData| {
            encode_history_frames_bounded(
                &[block],
                false,
                usize::MAX,
                usize::MAX,
                usize::MAX,
                usize::MAX,
                usize::MAX,
            )
            .unwrap()
            .pop()
            .unwrap()
        };
        let frames = [
            encode_one(sample_block(70, "obsolete")),
            encode_clear_tombstone(123),
            encode_one(sample_block(2, "current")),
        ];
        atomic_write(&history, |file| {
            for frame in &frames {
                file.write_all(&(frame.len() as u32).to_le_bytes())?;
                file.write_all(frame)?;
            }
            Ok(())
        })
        .unwrap();

        let loaded = read_history_records_with_retained_budget(
            &history,
            false,
            usize::MAX,
            UndecodablePolicy::Reject,
            None,
        )
        .unwrap();
        assert_eq!(loaded.seen_ids, Some(HashSet::from([2])));
        assert_eq!(loaded.blocks.front().map(|block| block.id), Some(2));
    }

    /// The failure bar's Retry has to do different things for different
    /// fail-closed states. A save refusing because the load failed is the
    /// refusal working as designed — saving again just refuses again — so that
    /// pane reloads instead. Everything else is a save worth re-attempting.
    #[test]
    fn retrying_a_stuck_pane_reloads_only_when_the_load_is_what_failed() {
        assert_eq!(
            history_retry_action(&HistoryLoadOutcome::Failed {
                kind: io::ErrorKind::InvalidData,
                message: Arc::from("history frame is corrupt"),
            }),
            HistoryRetryAction::ReloadFirst
        );
        for (label, resumable) in [
            ("idle", HistoryLoadOutcome::Idle),
            ("pending", HistoryLoadOutcome::Pending),
            ("loaded", HistoryLoadOutcome::Loaded),
        ] {
            assert_eq!(
                history_retry_action(&resumable),
                HistoryRetryAction::SaveAgain,
                "{label}"
            );
        }
        assert_eq!(BLOCK_HISTORY_PERSIST_OPERATION, "Save Block history");
    }

    #[test]
    fn a_failed_load_blocks_ordinary_saves_until_retry_reloads() {
        let failed = HistoryLoadOutcome::Failed {
            kind: io::ErrorKind::PermissionDenied,
            message: Arc::from("permission denied"),
        };
        let error = refuse_save_for_failed_load(&failed).expect("must refuse");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("refusing to overwrite"));
        for resumable in [
            HistoryLoadOutcome::Idle,
            HistoryLoadOutcome::Pending,
            HistoryLoadOutcome::Loaded,
        ] {
            assert!(
                refuse_save_for_failed_load(&resumable).is_none(),
                "{resumable:?}"
            );
        }
    }

    /// Explicit Clear is the user's answer to a Failed load (forge
    /// ExplicitReplace bypass). Planning a pending Clear must keep the
    /// replacement save, and `save_history` must not apply the ordinary
    /// refuse gate while Clears are armed — otherwise Clear parks a sticky
    /// refusal and never writes the tombstone.
    #[test]
    fn armed_clear_keeps_explicit_replace_when_load_failed() {
        let target = HistoryTarget {
            path: PathBuf::from("/tmp/anvil-clear-failed-load.bin"),
            compress: false,
        };
        let pending = VecDeque::from([target.clone()]);
        let saves = plan_history_saves(&pending, Some(target));
        assert_eq!(saves.len(), 1);
        assert!(saves[0].explicit_replace);
        // Ordinary refuse still describes Failed; Clear skips that gate.
        assert!(refuse_save_for_failed_load(&HistoryLoadOutcome::Failed {
            kind: io::ErrorKind::InvalidData,
            message: Arc::from("corrupt"),
        })
        .is_some());
    }

    /// ReloadFirst must revalidate without reinstalling cards, then save.
    /// The revalidate body probes via read_history_records_reserved and
    /// updates baselines — it must never push_back into the live document.
    #[test]
    fn reload_first_revalidate_does_not_reinstall_cards() {
        let source = include_str!("history.rs");
        let revalidate = source
            .split("fn revalidate_failed_history_load(&self) -> io::Result<()> {")
            .nth(1)
            .expect("revalidate_failed_history_load")
            .split("\n    /// Save block history without risking")
            .next()
            .expect("revalidate closes before save_history docs");
        assert!(
            revalidate.contains("read_history_records_reserved"),
            "ReloadFirst must probe the file again"
        );
        assert!(
            !revalidate.contains("push_back")
                && !revalidate.contains("mutate_block_data_and_redraw"),
            "ReloadFirst must not reinstall cards under live blocks"
        );
        let retry = source
            .split("pub(crate) fn retry_history_persistence(&self) -> io::Result<()> {")
            .nth(1)
            .expect("retry_history_persistence")
            .split("\n    /// Lift a Failed load")
            .next()
            .expect("retry closes before revalidate docs");
        assert!(
            retry.contains("HistoryRetryAction::ReloadFirst")
                && retry.contains("revalidate_failed_history_load()?")
                && retry.contains("self.save_history()"),
            "ReloadFirst must revalidate then save"
        );
    }

    /// `save_history` skips the Failed-load refuse while Clears are armed and
    /// lifts Failed → Idle so Retry becomes SaveAgain after the replacement.
    #[test]
    fn save_history_lifts_failed_load_when_clear_is_armed() {
        let source = include_str!("history.rs");
        let save = source
            .split("pub fn save_history(&self) -> io::Result<()> {")
            .nth(1)
            .expect("save_history")
            .split("\n    pub fn load_history")
            .next()
            .expect("save_history closes before load_history");
        assert!(
            save.contains("has_pending_clear")
                && save.contains("HistoryLoadOutcome::Idle")
                && save.contains("refuse_save_for_failed_load"),
            "armed Clear must lift Failed and skip the ordinary refuse gate"
        );
    }

    #[test]
    fn save_history_enqueues_under_the_labeled_block_history_operation() {
        let source = include_str!("history.rs");
        let save = source
            .split("pub fn save_history(&self) -> io::Result<()> {")
            .nth(1)
            .expect("save_history")
            .split("\n    pub fn load_history")
            .next()
            .expect("save_history closes before load_history");
        assert!(
            save.contains("enqueue_history_saves("),
            "save_history must hand the write to the persistence worker"
        );
        assert!(
            !save.contains("execute_history_saves("),
            "save_history must not keep the sync GTK-thread write path"
        );
        assert!(
            source.contains("persistence::enqueue_weighted(")
                && source.contains("BLOCK_HISTORY_PERSIST_OPERATION"),
            "enqueue_history_saves must label the job Save Block history"
        );
    }

    // These two integration tests consume the process-global persistence
    // failure queue. Independent temp paths do not isolate that queue: without
    // this lock the success test can steal the failure test's labeled result.
    static LABELED_WORKER_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn concurrent_close_writes_merge_for_one_archive() {
        let dir = TestDir::new("closing-panes");
        let path = dir.path().join("history.bin");
        let (release, wait) = std::sync::mpsc::sync_channel(1);
        persistence::enqueue(
            persistence::PersistenceKey::unique_for_path("history-test-gate", &path),
            "Hold the worker until both saves are queued",
            move || {
                wait.recv_timeout(Duration::from_secs(5))
                    .map_err(io::Error::other)
            },
        )
        .unwrap();
        let saves = vec![super::PlannedHistorySave {
            target: HistoryTarget {
                path: path.clone(),
                compress: false,
            },
            explicit_replace: false,
        }];
        for (id, command) in [(1, "first-write"), (2, "second-write")] {
            let baselines = Arc::new(Mutex::new(HashMap::new()));
            replace_history_baseline(
                &baselines,
                path.clone(),
                Some(HistoryRevision::Missing),
                None,
            );
            enqueue_history_saves(
                baselines,
                Arc::new(Mutex::new(VecDeque::new())),
                vec![sample_block(id, command)],
                saves.clone(),
                true,
                &super::HistoryCheckpoint::default(),
            )
            .unwrap();
        }
        let (finished, done) = std::sync::mpsc::sync_channel(1);
        persistence::enqueue(
            persistence::PersistenceKey::unique_for_path("history-test-drain", &path),
            "Wait for both final history saves",
            move || finished.send(()).map_err(io::Error::other),
        )
        .unwrap();
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();

        let reread = read_history_records(&path, false, 10, UndecodablePolicy::Reject).unwrap();
        let commands: Vec<_> = reread
            .blocks
            .iter()
            .map(|block| block.cmd.as_str())
            .collect();
        assert_eq!(commands, ["first-write", "second-write"]);
    }

    #[test]
    fn labeled_enqueue_failure_drains_onto_the_sticky_surface() {
        let _worker = LABELED_WORKER_TEST_LOCK.lock().unwrap();
        let dir = TestDir::new("labeled-enqueue-fail");
        let path = dir.path().join("history.bin");
        let guard = HistoryFileLock::acquire(&path).unwrap();
        let baselines = Arc::new(Mutex::new(HashMap::new()));
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let saves = vec![super::PlannedHistorySave {
            target: HistoryTarget {
                path: path.clone(),
                compress: false,
            },
            explicit_replace: false,
        }];
        // Drain any leftover global-worker failures from earlier tests.
        let _ = persistence::drain_failures();
        enqueue_history_saves(
            Arc::clone(&baselines),
            Arc::clone(&pending),
            vec![sample_block(1, "blocked")],
            saves,
            false,
            &super::HistoryCheckpoint::default(),
        )
        .expect("admission must succeed; the lock only fails the write");

        let mut failures = Vec::new();
        for _ in 0..100 {
            failures = persistence::drain_failures();
            if !failures.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        drop(guard);
        assert!(
            failures.iter().any(|failure| {
                failure.operation == BLOCK_HISTORY_PERSIST_OPERATION
                    && persistence_failure_surface(&failure.operation)
                        == PersistenceFailureSurface::BlockHistoryBar
            }),
            "expected Sticky-labeled failure, got {failures:?}"
        );
        assert!(baselines.lock().unwrap().is_empty());
    }

    #[test]
    fn labeled_enqueue_success_commits_baseline_from_the_worker() {
        let _worker = LABELED_WORKER_TEST_LOCK.lock().unwrap();
        let dir = TestDir::new("labeled-enqueue-ok");
        let path = dir.path().join("history.bin");
        let baselines = Arc::new(Mutex::new(HashMap::new()));
        // Seed Missing so the worker's first write is authoritative and grants
        // revision deletion authority (empty observation would only stale-merge).
        replace_history_baseline(
            &baselines,
            path.clone(),
            Some(HistoryRevision::Missing),
            None,
        );
        let pending = Arc::new(Mutex::new(VecDeque::new()));
        let saves = vec![super::PlannedHistorySave {
            target: HistoryTarget {
                path: path.clone(),
                compress: false,
            },
            explicit_replace: false,
        }];
        let _ = persistence::drain_failures();
        enqueue_history_saves(
            Arc::clone(&baselines),
            Arc::clone(&pending),
            vec![sample_block(3, "async-ok")],
            saves,
            false,
            &super::HistoryCheckpoint::default(),
        )
        .unwrap();

        let mut saw_present_revision = false;
        for _ in 0..100 {
            if baselines
                .lock()
                .unwrap()
                .get(&path)
                .is_some_and(|baseline| {
                    matches!(baseline.revision, Some(HistoryRevision::Present { .. }))
                })
            {
                saw_present_revision = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_present_revision,
            "worker must commit Present revision authority after an authoritative write"
        );
        assert!(persistence::drain_failures().is_empty());
        let loaded =
            read_history_records(&path, false, usize::MAX, UndecodablePolicy::Reject).unwrap();
        assert_eq!(loaded.blocks.front().map(|block| block.id), Some(3));
    }
}

#[cfg(test)]
#[path = "history_fault_tests.rs"]
mod history_fault_tests;
