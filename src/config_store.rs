//! Transactional configuration persistence, validation, and backup recovery.
//!
//! anvil is a `NON_UNIQUE` application: several windows may hold an in-memory
//! configuration at once. This module prevents an older window from silently
//! overwriting a newer on-disk edit by combining a process-safe lock with an
//! optimistic content revision. Writes use unique sibling temporary files,
//! durable renames, and two rotating known-good backups.

use relm4::gtk;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use gtk::gdk::RGBA;

use crate::cli::ReportFormat;
use crate::config::{self, Config};
use crate::keybindings::Action;
use jterm_core::keybindings::{is_unbind_token, parse, Chord};

const LOCK_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ConfigRevision {
    Missing,
    Present { content: Box<[u8]>, hash: u64 },
}

impl fmt::Debug for ConfigRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("Missing"),
            Self::Present { content, hash } => f
                .debug_struct("Present")
                .field("bytes", &content.len())
                .field("hash", hash)
                .finish(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum ConfigWriteError {
    Conflict { path: PathBuf },
    Locked { path: PathBuf },
    RevisionUnavailable { path: PathBuf },
    InvalidConfig { path: PathBuf, errors: usize },
    BackupUnavailable { path: PathBuf },
    Io(String),
}

impl ConfigWriteError {
    pub(crate) fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict { .. })
    }
}

impl std::error::Error for ConfigWriteError {}

impl fmt::Display for ConfigWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { path } => write!(
                f,
                "{} changed in another window or editor; reload it before saving",
                path.display()
            ),
            Self::Locked { path } => write!(
                f,
                "timed out waiting for the configuration write lock {}",
                path.display()
            ),
            Self::RevisionUnavailable { path } => write!(
                f,
                "cannot safely save {} because its starting revision is unavailable",
                path.display()
            ),
            Self::InvalidConfig { path, errors } => write!(
                f,
                "refusing to overwrite {} because validation found {errors} error(s)",
                path.display()
            ),
            Self::BackupUnavailable { path } => write!(
                f,
                "no valid configuration backup is available for {}",
                path.display()
            ),
            Self::Io(message) => f.write_str(message),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigLockStatus {
    Clear,
    Active,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConfigIssueSeverity {
    Warning,
    Error,
}

impl ConfigIssueSeverity {
    fn label(self) -> &'static str {
        match self {
            Self::Warning => "warn",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ConfigIssue {
    severity: ConfigIssueSeverity,
    level: ConfigIssueSeverity,
    key: String,
    path: String,
    message: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ConfigValidationReport {
    path: String,
    exists: bool,
    valid: bool,
    issues: Vec<ConfigIssue>,
    errors: usize,
    warnings: usize,
}

impl ConfigValidationReport {
    fn new(path: &Path, exists: bool) -> Self {
        Self {
            path: path.display().to_string(),
            exists,
            valid: true,
            issues: Vec::new(),
            errors: 0,
            warnings: 0,
        }
    }

    fn push(
        &mut self,
        severity: ConfigIssueSeverity,
        key: impl Into<String>,
        message: impl Into<String>,
    ) {
        match severity {
            ConfigIssueSeverity::Warning => self.warnings += 1,
            ConfigIssueSeverity::Error => {
                self.errors += 1;
                self.valid = false;
            }
        }
        let key = key.into();
        self.issues.push(ConfigIssue {
            severity,
            level: severity,
            path: key.clone(),
            key,
            message: message.into(),
        });
    }

    fn warning(&mut self, key: impl Into<String>, message: impl Into<String>) {
        self.push(ConfigIssueSeverity::Warning, key, message);
    }

    fn error(&mut self, key: impl Into<String>, message: impl Into<String>) {
        self.push(ConfigIssueSeverity::Error, key, message);
    }

    pub(crate) fn exists(&self) -> bool {
        self.exists
    }

    pub(crate) fn errors(&self) -> usize {
        self.errors
    }

    pub(crate) fn warnings(&self) -> usize {
        self.warnings
    }

    pub(crate) fn healthy(&self) -> bool {
        self.errors == 0
    }
}

fn io_error(operation: &str, path: &Path, error: impl fmt::Display) -> ConfigWriteError {
    ConfigWriteError::Io(format!("{operation} {}: {error}", path.display()))
}

fn fingerprint(bytes: &[u8]) -> ConfigRevision {
    let mut hash = FNV_OFFSET;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    ConfigRevision::Present {
        content: bytes.to_vec().into_boxed_slice(),
        hash,
    }
}

fn revision_from_content(content: Option<&[u8]>) -> ConfigRevision {
    content.map_or(ConfigRevision::Missing, fingerprint)
}

fn validate_private_regular_file(file: &fs::File, path: &Path) -> io::Result<fs::Metadata> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular private file", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if metadata.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} must have exactly one hard link", path.display()),
            ));
        }
        // SAFETY: geteuid has no preconditions and only reads process state.
        if metadata.uid() != unsafe { nix::libc::geteuid() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not owned by the current user", path.display()),
            ));
        }
        if metadata.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} must not be writable by group or other users",
                    path.display()
                ),
            ));
        }
    }
    Ok(metadata)
}

/// Read a private regular file through a no-follow, nonblocking descriptor.
/// The second size check catches a file that grows after metadata inspection.
pub(crate) fn read_private_bytes(path: &Path, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = validate_private_regular_file(&file, path)?;
    if metadata.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("{} exceeds {max_bytes} bytes", path.display()),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("{} exceeds {max_bytes} bytes", path.display()),
        ));
    }
    Ok(Some(bytes))
}

pub(crate) fn read_config_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_private_bytes(path, MAX_CONFIG_BYTES)
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, ConfigWriteError> {
    read_config_bytes(path).map_err(|error| io_error("read", path, error))
}

pub(crate) fn read_config_text(path: &Path) -> io::Result<Option<String>> {
    read_config_bytes(path)?.map_or(Ok(None), |bytes| {
        String::from_utf8(bytes).map(Some).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not valid UTF-8", path.display()),
            )
        })
    })
}

fn revision_at(path: &Path) -> Result<ConfigRevision, ConfigWriteError> {
    let content = read_optional(path)?;
    Ok(revision_from_content(content.as_deref()))
}

pub(crate) fn current_revision() -> Result<ConfigRevision, ConfigWriteError> {
    revision_at(&config::config_file_path())
}

fn backup_path_for(path: &Path) -> PathBuf {
    path.with_extension("toml.bak")
}

fn secondary_backup_path_for(path: &Path) -> PathBuf {
    path.with_extension("toml.bak.1")
}

fn before_restore_path_for(path: &Path) -> PathBuf {
    path.with_extension("toml.before-restore")
}

fn lock_path_for(path: &Path) -> PathBuf {
    path.with_extension("toml.lock")
}

pub(crate) fn backup_paths() -> [PathBuf; 2] {
    let path = config::config_file_path();
    [backup_path_for(&path), secondary_backup_path_for(&path)]
}

#[cfg(unix)]
fn validate_existing_parent(parent: &Path) -> Result<fs::File, ConfigWriteError> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(parent)
        .map_err(|error| io_error("open directory", parent, error))?;
    let metadata = directory
        .metadata()
        .map_err(|error| io_error("inspect directory", parent, error))?;
    if !metadata.is_dir() {
        return Err(ConfigWriteError::Io(format!(
            "{} is not a configuration directory",
            parent.display()
        )));
    }
    // A pathname lock protects its namespace only while another uid cannot
    // replace entries behind the descriptor. Owner-readable 0755 project
    // roots remain valid explicit config parents; writable shared dirs do not.
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() }
        || metadata.permissions().mode() & 0o022 != 0
    {
        return Err(ConfigWriteError::Io(format!(
            "{} must be owned by the current user and not group/world writable",
            parent.display()
        )));
    }
    Ok(directory)
}

#[cfg(not(unix))]
fn validate_existing_parent(parent: &Path) -> Result<fs::File, ConfigWriteError> {
    let directory =
        fs::File::open(parent).map_err(|error| io_error("open directory", parent, error))?;
    if directory
        .metadata()
        .map_err(|error| io_error("inspect directory", parent, error))?
        .is_dir()
    {
        Ok(directory)
    } else {
        Err(ConfigWriteError::Io(format!(
            "{} is not a configuration directory",
            parent.display()
        )))
    }
}

/// Create a missing parent privately or validate an existing final directory
/// entry without following a symlink. Existing directories are never chmodded.
pub(crate) fn ensure_config_parent(path: &Path) -> Result<(), ConfigWriteError> {
    if path.file_name().is_none() {
        return Err(ConfigWriteError::Io(format!(
            "{} has no file name",
            path.display()
        )));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    match fs::symlink_metadata(parent) {
        Ok(_) => {
            validate_existing_parent(parent)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|error| io_error("create directory", parent, error))?;
            }
            #[cfg(not(unix))]
            fs::create_dir_all(parent)
                .map_err(|error| io_error("create directory", parent, error))?;
            validate_existing_parent(parent)?;
        }
        Err(error) => return Err(io_error("inspect directory", parent, error)),
    }
    Ok(())
}

#[cfg(unix)]
fn try_lock_exclusive(file: &fs::File) -> io::Result<bool> {
    // SAFETY: `file` owns a live descriptor for the duration of this call;
    // `flock` neither retains pointers nor accesses Rust-managed memory.
    let result =
        unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_EX | nix::libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error
        .raw_os_error()
        .is_some_and(|code| code == nix::libc::EAGAIN || code == nix::libc::EWOULDBLOCK)
    {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(not(unix))]
fn try_lock_exclusive(_file: &fs::File) -> io::Result<bool> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "configuration locking is only supported on Unix",
    ))
}

#[cfg(unix)]
fn unlock(file: &fs::File) {
    // SAFETY: see `try_lock_exclusive`; the descriptor remains live here.
    if unsafe { nix::libc::flock(file.as_raw_fd(), nix::libc::LOCK_UN) } != 0 {
        log::warn!(
            "Failed to release configuration write lock: {}",
            io::Error::last_os_error()
        );
    }
}

#[cfg(not(unix))]
fn unlock(_file: &fs::File) {}

fn set_private_permissions(file: &fs::File, path: &Path) -> Result<(), ConfigWriteError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| io_error("set permissions on", path, error))?;
    }
    Ok(())
}

fn open_lock_file(
    path: &Path,
    create: bool,
    tighten_permissions: bool,
) -> Result<fs::File, ConfigWriteError> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    if create {
        options.create(true).write(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
    }
    let file = options
        .open(path)
        .map_err(|error| io_error("open lock", path, error))?;
    validate_private_regular_file(&file, path)
        .map_err(|error| io_error("inspect lock", path, error))?;
    if tighten_permissions {
        set_private_permissions(&file, path)?;
    }
    Ok(file)
}

fn lock_status_for(config_path: &Path) -> ConfigLockStatus {
    let path = lock_path_for(config_path);
    let parent = config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = match validate_existing_parent(parent) {
        Ok(directory) => directory,
        Err(_)
            if fs::symlink_metadata(parent)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return ConfigLockStatus::Clear;
        }
        Err(_) => return ConfigLockStatus::Unavailable,
    };
    match try_lock_exclusive(&directory) {
        Ok(false) => return ConfigLockStatus::Active,
        Err(_) => return ConfigLockStatus::Unavailable,
        Ok(true) => {}
    }

    // Diagnostics are read-only: never create/chmod a lock merely to report it.
    let file = match open_lock_file(&path, false, false) {
        Ok(file) => file,
        Err(_)
            if fs::symlink_metadata(&path)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            unlock(&directory);
            return ConfigLockStatus::Clear;
        }
        Err(_) => {
            unlock(&directory);
            return ConfigLockStatus::Unavailable;
        }
    };
    let status = match try_lock_exclusive(&file) {
        Ok(true) => {
            unlock(&file);
            ConfigLockStatus::Clear
        }
        Ok(false) => ConfigLockStatus::Active,
        Err(_) => ConfigLockStatus::Unavailable,
    };
    unlock(&directory);
    status
}

pub(crate) fn lock_status() -> ConfigLockStatus {
    lock_status_for(&config::config_file_path())
}

/// Short-lived namespace lock for other private files stored beside the
/// configuration (for example the one-shot Agent snapshot). Holding the final
/// directory inode prevents two anvil processes from both consuming the same
/// pathname or racing a replace against an unlink.
pub(crate) struct PrivateParentLock {
    directory: fs::File,
}

impl PrivateParentLock {
    pub(crate) fn acquire(target: &Path) -> Result<Self, ConfigWriteError> {
        ensure_config_parent(target)?;
        let parent = target
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let directory = validate_existing_parent(parent)?;
        let started = Instant::now();
        loop {
            match try_lock_exclusive(&directory) {
                Ok(true) => return Ok(Self { directory }),
                Ok(false) if started.elapsed() < LOCK_TIMEOUT => {
                    thread::sleep(Duration::from_millis(25));
                }
                Ok(false) => {
                    return Err(ConfigWriteError::Locked {
                        path: parent.to_path_buf(),
                    });
                }
                Err(error) => return Err(io_error("lock directory", parent, error)),
            }
        }
    }
}

impl Drop for PrivateParentLock {
    fn drop(&mut self) {
        unlock(&self.directory);
    }
}

struct ConfigFileLock {
    directory: fs::File,
    file: fs::File,
}

impl ConfigFileLock {
    fn acquire(config_path: &Path) -> Result<Self, ConfigWriteError> {
        Self::acquire_with_timeout(config_path, LOCK_TIMEOUT)
    }

    fn acquire_with_timeout(
        config_path: &Path,
        timeout: Duration,
    ) -> Result<Self, ConfigWriteError> {
        ensure_config_parent(config_path)?;
        let parent = config_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let directory = validate_existing_parent(parent)?;
        let path = lock_path_for(config_path);
        let start = Instant::now();
        loop {
            match try_lock_exclusive(&directory) {
                Ok(true) => break,
                Ok(false) if start.elapsed() < timeout => {
                    thread::sleep(Duration::from_millis(25));
                }
                Ok(false) => return Err(ConfigWriteError::Locked { path }),
                Err(error) => return Err(io_error("lock directory", parent, error)),
            }
        }

        let file = open_lock_file(&path, true, true)?;
        loop {
            match try_lock_exclusive(&file) {
                Ok(true) => return Ok(Self { directory, file }),
                Ok(false) if start.elapsed() < timeout => {
                    thread::sleep(Duration::from_millis(25));
                }
                Ok(false) => return Err(ConfigWriteError::Locked { path }),
                Err(error) => return Err(io_error("lock", &path, error)),
            }
        }
    }
}

impl Drop for ConfigFileLock {
    fn drop(&mut self) {
        unlock(&self.file);
        unlock(&self.directory);
    }
}

fn unique_sibling(target: &Path, label: &str) -> Result<PathBuf, ConfigWriteError> {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .ok_or_else(|| ConfigWriteError::Io(format!("{} has no file name", target.display())))?;
    let nonce = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut staged_name = std::ffi::OsString::from(".");
    staged_name.push(name);
    staged_name.push(format!(".{label}.{}.{nonce}", std::process::id()));
    Ok(parent.join(staged_name))
}

fn stage_private_file(
    target: &Path,
    label: &str,
    contents: &[u8],
) -> Result<PathBuf, ConfigWriteError> {
    for _ in 0..16 {
        let path = unique_sibling(target, label)?;
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error("create temporary file", &path, error)),
        };
        if let Err(error) = set_private_permissions(&file, &path) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        if let Err(error) = file.write_all(contents).and_then(|_| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(io_error("write", &path, error));
        }
        return Ok(path);
    }
    Err(ConfigWriteError::Io(format!(
        "could not allocate a unique temporary file beside {}",
        target.display()
    )))
}

fn sync_parent(path: &Path) -> Result<(), ConfigWriteError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    validate_existing_parent(parent)?
        .sync_all()
        .map_err(|error| io_error("sync directory", parent, error))
}

pub(crate) fn sync_config_parent(path: &Path) -> Result<(), ConfigWriteError> {
    sync_parent(path)
}

fn replace_with_staged(staged: &Path, target: &Path) -> Result<(), ConfigWriteError> {
    fs::rename(staged, target).map_err(|error| io_error("replace", target, error))?;
    sync_parent(target)
}

fn atomic_replace(target: &Path, contents: &[u8]) -> Result<(), ConfigWriteError> {
    if contents.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigWriteError::Io(format!(
            "refusing to write {} bytes to {}; limit is {MAX_CONFIG_BYTES}",
            contents.len(),
            target.display()
        )));
    }
    let staged = stage_private_file(target, "tmp", contents)?;
    if let Err(error) = replace_with_staged(&staged, target) {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    Ok(())
}

/// Write non-config private state through the same validated parent and atomic
/// replacement machinery, with the caller's tighter format-specific budget.
pub(crate) fn write_private_bytes(
    target: &Path,
    contents: &[u8],
    max_bytes: usize,
) -> Result<(), ConfigWriteError> {
    if contents.len() > max_bytes {
        return Err(ConfigWriteError::Io(format!(
            "refusing to write {} bytes to {}; limit is {max_bytes}",
            contents.len(),
            target.display()
        )));
    }
    ensure_config_parent(target)?;
    atomic_replace(target, contents)
}

fn rotate_backups(config_path: &Path, current: &[u8]) -> Result<(), ConfigWriteError> {
    let primary = backup_path_for(config_path);
    let secondary = secondary_backup_path_for(config_path);
    if let Some(previous_primary) = read_optional(&primary)? {
        atomic_replace(&secondary, &previous_primary)?;
    }
    atomic_replace(&primary, current)
}

fn apply_config_to_table(config: &Config, table: &mut toml::Table) {
    table.insert("opacity".into(), toml::Value::Float(config.window_opacity));
    table.insert(
        "scrollback".into(),
        toml::Value::Integer(config.terminal_scrollback_lines as i64),
    );
    table.insert("font".into(), toml::Value::String(config.font_desc.clone()));
    table.insert(
        "font_scale".into(),
        toml::Value::Float(config.default_font_scale),
    );
    if let Some(size) = config.ui_font_size {
        table.insert("ui_font_size".into(), toml::Value::Float(size));
        table.insert(
            "ui_font_size_absolute".into(),
            toml::Value::Boolean(config.ui_font_size_absolute),
        );
    } else {
        table.remove("ui_font_size");
        table.remove("ui_font_size_absolute");
    }
    if let Some(scale) = config.ui_font_scale {
        table.insert("ui_font_scale".into(), toml::Value::Float(scale));
    } else {
        table.remove("ui_font_scale");
    }
    table.insert(
        "theme".into(),
        toml::Value::String(config.theme_name.clone()),
    );
    table.insert(
        "terminal_mode".into(),
        toml::Value::String(config.terminal_mode_for_save().as_str().to_string()),
    );
    table.insert(
        "tab_placement".into(),
        toml::Value::String(config.tab_placement.as_str().to_string()),
    );
    table.insert(
        "sidebar_view".into(),
        toml::Value::String(config.sidebar_view.as_str().to_string()),
    );
    table.insert(
        "sidebar_visible".into(),
        toml::Value::Boolean(config.sidebar_visible),
    );
    table.insert(
        "agent_workspace_enabled".into(),
        toml::Value::Boolean(config.agent_workspace_enabled),
    );
    table.insert(
        "jsh_update_check".into(),
        toml::Value::String(config.jsh_update_check.as_str().to_string()),
    );
    table.insert(
        "sidebar_width".into(),
        toml::Value::Integer(config.sidebar_width as i64),
    );
    table.insert(
        "tab_width".into(),
        toml::Value::Integer(config.tab_width as i64),
    );
    table.insert(
        "block_compact".into(),
        toml::Value::Boolean(config.block_compact),
    );
    table.insert(
        "show_welcome_on_startup".into(),
        toml::Value::Boolean(config.show_welcome_on_startup),
    );
    table.insert(
        "wallpaper_animation".into(),
        toml::Value::Boolean(config.wallpaper_animation),
    );
    table.insert(
        "workspace_wallpaper".into(),
        toml::Value::Boolean(config.workspace_wallpaper),
    );
    table.insert(
        "welcome_theme".into(),
        toml::Value::String(config.welcome_theme.as_str().to_string()),
    );
    table.insert(
        "eva_companion_enabled".into(),
        toml::Value::Boolean(config.eva_companion_enabled),
    );
    table.insert(
        "ascii_organism_enabled".into(),
        toml::Value::Boolean(config.ascii_organism_enabled),
    );
    table.insert(
        "ascii_organism_care_enabled".into(),
        toml::Value::Boolean(config.ascii_organism_care_enabled),
    );
    if let Some(motion) = config.ascii_organism_motion {
        table.insert(
            "ascii_organism_motion".into(),
            toml::Value::String(motion.as_str().to_string()),
        );
    } else {
        table.remove("ascii_organism_motion");
    }
    table.insert(
        "command_history_enabled".into(),
        toml::Value::Boolean(config.command_history_enabled),
    );
    table.insert("ai_enabled".into(), toml::Value::Boolean(config.ai_enabled));
    table.insert(
        "ai_panel_visible".into(),
        toml::Value::Boolean(config.ai_panel_visible),
    );
    table.insert(
        "ai_panel_width".into(),
        toml::Value::Integer(config.ai_panel_width as i64),
    );
    table.insert(
        "ai_provider".into(),
        toml::Value::String(config.ai_provider.clone()),
    );
    table.insert(
        "ai_base_url".into(),
        toml::Value::String(config.ai_base_url.clone()),
    );
    table.insert(
        "ai_model".into(),
        toml::Value::String(config.ai_model.clone()),
    );
    table.insert(
        "ai_max_tokens".into(),
        toml::Value::Integer(config.ai_max_tokens as i64),
    );
    table.insert(
        "ai_redact_secrets".into(),
        toml::Value::Boolean(config.ai_redact_secrets),
    );
    table.insert("ai_stream".into(), toml::Value::Boolean(config.ai_stream));
    // Only the file-configured key path is persisted; the ANVIL_AI_API_KEY_FILE
    // override is applied at client construction and never reaches Config.
    match &config.ai_api_key_file {
        Some(path) => {
            table.insert("ai_api_key_file".into(), toml::Value::String(path.clone()));
        }
        None => {
            table.remove("ai_api_key_file");
        }
    }
    table.insert(
        "agent_enabled".into(),
        toml::Value::Boolean(config.agent_enabled),
    );
    table.insert(
        "agent_max_turns".into(),
        toml::Value::Integer(config.agent_max_turns as i64),
    );
    table.insert(
        "agent_auto_approve_readonly".into(),
        toml::Value::Boolean(false),
    );
    table.insert(
        "command_correction_enabled".into(),
        toml::Value::Boolean(config.command_correction_enabled),
    );
    table.insert(
        "notify_long_blocks".into(),
        toml::Value::Boolean(config.notify_long_blocks),
    );
    table.insert(
        "allow_remote_clipboard_write".into(),
        toml::Value::Boolean(config.allow_remote_clipboard_write),
    );

    // Replace the whole array: entries are edited as a set in the settings
    // dialog, so a partial merge could resurrect a removed host. A fresh config
    // with zero hosts writes no key; an existing key persists as `[]` so an
    // explicit "no hosts" survives.
    if table.contains_key("remote_hosts") || !config.remote_hosts.is_empty() {
        let hosts: Vec<toml::Value> = config
            .remote_hosts
            .iter()
            .map(config::remote_host_to_toml)
            .collect();
        table.insert("remote_hosts".into(), toml::Value::Array(hosts));
    }

    let mut colors = table
        .remove("colors")
        .and_then(|value| value.as_table().cloned())
        .unwrap_or_default();
    colors.insert(
        "foreground".into(),
        toml::Value::String(config::rgba_to_hex(&config.foreground)),
    );
    colors.insert(
        "background".into(),
        toml::Value::String(config::rgba_to_hex(&config.background)),
    );
    colors.insert(
        "cursor".into(),
        toml::Value::String(config::rgba_to_hex(&config.cursor)),
    );
    colors.insert(
        "cursor_foreground".into(),
        toml::Value::String(config::rgba_to_hex(&config.cursor_foreground)),
    );
    table.insert("colors".into(), toml::Value::Table(colors));
}

fn save_config_to_path(
    path: &Path,
    config: &Config,
    expected: Option<&ConfigRevision>,
) -> Result<ConfigRevision, ConfigWriteError> {
    ensure_config_parent(path)?;

    let _lock = ConfigFileLock::acquire(path)?;
    let current = read_optional(path)?;
    let actual_revision = revision_from_content(current.as_deref());
    let Some(expected_revision) = expected else {
        return Err(ConfigWriteError::RevisionUnavailable {
            path: path.to_path_buf(),
        });
    };
    if &actual_revision != expected_revision {
        return Err(ConfigWriteError::Conflict {
            path: path.to_path_buf(),
        });
    }

    let mut table = match current.as_deref() {
        Some(bytes) => {
            let text = std::str::from_utf8(bytes).map_err(|_| ConfigWriteError::InvalidConfig {
                path: path.to_path_buf(),
                errors: 1,
            })?;
            text.parse::<toml::Table>()
                .map_err(|_| ConfigWriteError::InvalidConfig {
                    path: path.to_path_buf(),
                    errors: 1,
                })?
        }
        None => toml::Table::new(),
    };

    let validation = validate_table(path, &table);
    if validation.errors() > 0 {
        return Err(ConfigWriteError::InvalidConfig {
            path: path.to_path_buf(),
            errors: validation.errors(),
        });
    }

    apply_config_to_table(config, &mut table);
    // The disk snapshot may be valid while the edited in-memory settings are
    // not. Reject the merged result before staging or rotating known-good
    // backups, using the same policy that a subsequent reload will enforce.
    let validation = validate_table(path, &table);
    if validation.errors() > 0 {
        return Err(ConfigWriteError::InvalidConfig {
            path: path.to_path_buf(),
            errors: validation.errors(),
        });
    }
    let mut rendered = table.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    let rendered = rendered.into_bytes();
    if rendered.len() as u64 > MAX_CONFIG_BYTES {
        return Err(ConfigWriteError::Io(format!(
            "refusing to save {} because the rendered configuration is {} bytes; limit is {MAX_CONFIG_BYTES}",
            path.display(),
            rendered.len()
        )));
    }
    if current.as_deref() == Some(rendered.as_slice()) {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC);
        }
        let file = options
            .open(path)
            .map_err(|error| io_error("open", path, error))?;
        validate_private_regular_file(&file, path)
            .map_err(|error| io_error("inspect", path, error))?;
        set_private_permissions(&file, path)?;
        file.sync_all()
            .map_err(|error| io_error("sync", path, error))?;
        return Ok(actual_revision);
    }

    let staged = stage_private_file(path, "next", &rendered)?;
    if revision_at(path)? != actual_revision {
        let _ = fs::remove_file(&staged);
        return Err(ConfigWriteError::Conflict {
            path: path.to_path_buf(),
        });
    }
    if let Some(current) = current.as_deref() {
        if let Err(error) = rotate_backups(path, current) {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
    }
    // Editors do not take our advisory lock. Re-check after backup fsyncs so
    // bytes written during that slow window are not silently replaced.
    if revision_at(path)? != actual_revision {
        let _ = fs::remove_file(&staged);
        return Err(ConfigWriteError::Conflict {
            path: path.to_path_buf(),
        });
    }
    if let Err(error) = replace_with_staged(&staged, path) {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    Ok(fingerprint(&rendered))
}

pub(crate) fn save_config(
    config: &Config,
    expected: Option<&ConfigRevision>,
) -> Result<ConfigRevision, ConfigWriteError> {
    save_config_to_path(&config::config_file_path(), config, expected)
}

fn valid_backup(path: &Path) -> Result<Option<Vec<u8>>, ConfigWriteError> {
    let bytes = match read_optional(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(error) => {
            log::warn!(
                "Ignoring unreadable configuration backup {}: {error}",
                path.display()
            );
            return Ok(None);
        }
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(None);
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        return Ok(None);
    };
    if validate_table(path, &table).errors() > 0 {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn restore_backup_to_path(path: &Path) -> Result<(PathBuf, ConfigRevision), ConfigWriteError> {
    ensure_config_parent(path)?;
    let _lock = ConfigFileLock::acquire(path)?;

    let primary = backup_path_for(path);
    let secondary = secondary_backup_path_for(path);
    let (source, bytes) = if let Some(bytes) = valid_backup(&primary)? {
        (primary, bytes)
    } else if let Some(bytes) = valid_backup(&secondary)? {
        (secondary, bytes)
    } else {
        return Err(ConfigWriteError::BackupUnavailable {
            path: path.to_path_buf(),
        });
    };

    let current = read_optional(path)?;
    let expected_revision = revision_from_content(current.as_deref());
    let staged = stage_private_file(path, "restore", &bytes)?;
    if revision_at(path)? != expected_revision {
        let _ = fs::remove_file(&staged);
        return Err(ConfigWriteError::Conflict {
            path: path.to_path_buf(),
        });
    }
    if let Some(current) = current {
        if let Err(error) = atomic_replace(&before_restore_path_for(path), &current) {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
    }
    if revision_at(path)? != expected_revision {
        let _ = fs::remove_file(&staged);
        return Err(ConfigWriteError::Conflict {
            path: path.to_path_buf(),
        });
    }
    if let Err(error) = replace_with_staged(&staged, path) {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }
    Ok((source, fingerprint(&bytes)))
}

pub(crate) fn restore_backup() -> Result<(PathBuf, ConfigRevision), ConfigWriteError> {
    restore_backup_to_path(&config::config_file_path())
}

#[derive(Clone, Copy)]
enum ExpectedType {
    Number,
    Integer,
    String,
    Boolean,
    Table,
    Array,
}

impl ExpectedType {
    fn matches(self, value: &toml::Value) -> bool {
        match self {
            Self::Number => value.is_float() || value.is_integer(),
            Self::Integer => value.is_integer(),
            Self::String => value.is_str(),
            Self::Boolean => value.is_bool(),
            Self::Table => value.is_table(),
            Self::Array => value.is_array(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Integer => "integer",
            Self::String => "string",
            Self::Boolean => "boolean",
            Self::Table => "table",
            Self::Array => "array",
        }
    }
}

fn value_kind(value: &toml::Value) -> &'static str {
    match value {
        toml::Value::String(_) => "string",
        toml::Value::Integer(_) => "integer",
        toml::Value::Float(_) => "float",
        toml::Value::Boolean(_) => "boolean",
        toml::Value::Datetime(_) => "datetime",
        toml::Value::Array(_) => "array",
        toml::Value::Table(_) => "table",
    }
}

fn check_type(
    report: &mut ConfigValidationReport,
    table: &toml::Table,
    key: &str,
    expected: ExpectedType,
) {
    let Some(value) = table.get(key) else {
        return;
    };
    if !expected.matches(value) {
        report.error(
            key,
            format!(
                "must be a {}; found {}",
                expected.label(),
                value_kind(value)
            ),
        );
    }
}

fn number_value(table: &toml::Table, key: &str) -> Option<f64> {
    table.get(key).and_then(|value| {
        value
            .as_float()
            .or_else(|| value.as_integer().map(|integer| integer as f64))
    })
}

fn check_number_range(
    report: &mut ConfigValidationReport,
    table: &toml::Table,
    key: &str,
    minimum: f64,
    maximum: f64,
) {
    if let Some(value) = number_value(table, key) {
        if !value.is_finite() {
            report.warning(key, "must be finite; the safe default will be used");
        } else if !(minimum..=maximum).contains(&value) {
            report.warning(
                key,
                format!("is outside the supported range {minimum}..={maximum}; it will be clamped"),
            );
        }
    }
}

fn check_integer_range(
    report: &mut ConfigValidationReport,
    table: &toml::Table,
    key: &str,
    minimum: i64,
    maximum: i64,
) {
    if let Some(value) = table.get(key).and_then(toml::Value::as_integer) {
        if !(minimum..=maximum).contains(&value) {
            report.warning(
                key,
                format!("is outside the supported range {minimum}..={maximum}; it will be clamped"),
            );
        }
    }
}

fn check_enum(
    report: &mut ConfigValidationReport,
    table: &toml::Table,
    key: &str,
    accepted: &[&str],
) {
    let Some(value) = table.get(key).and_then(toml::Value::as_str) else {
        return;
    };
    if !accepted
        .iter()
        .any(|candidate| value.eq_ignore_ascii_case(candidate))
    {
        report.error(key, format!("must be one of: {}", accepted.join(", ")));
    }
}

fn check_nonempty_string(report: &mut ConfigValidationReport, table: &toml::Table, key: &str) {
    if table
        .get(key)
        .and_then(toml::Value::as_str)
        .is_some_and(|value| value.trim().is_empty())
    {
        report.error(key, "must not be empty");
    }
}

fn check_safe_text(
    report: &mut ConfigValidationReport,
    table: &toml::Table,
    key: &str,
    max_bytes: usize,
) {
    let Some(value) = table.get(key).and_then(toml::Value::as_str) else {
        return;
    };
    if !config::setting_text_is_safe(value, max_bytes) {
        report.error(
            key,
            format!(
                "must be non-empty, at most {max_bytes} bytes, and contain no control or invisible formatting characters"
            ),
        );
    }
}

fn check_absolute_path(report: &mut ConfigValidationReport, table: &toml::Table, key: &str) {
    let Some(value) = table.get(key).and_then(toml::Value::as_str) else {
        return;
    };
    if value.chars().any(char::is_control) {
        report.error(key, "must not contain control characters");
    }
    if value.chars().count() > 16 * 1_024 {
        report.error(key, "must not exceed 16384 characters");
    }
    if !value.trim().is_empty() && !Path::new(value).is_absolute() {
        report.error(key, "must be an absolute path; '~' is not expanded");
    }
}

fn check_absolute_or_home_path(
    report: &mut ConfigValidationReport,
    table: &toml::Table,
    key: &str,
) {
    let Some(value) = table.get(key).and_then(toml::Value::as_str) else {
        return;
    };
    if !config::configured_path_is_safe(value, true) {
        report.error(
            key,
            "must be a non-empty absolute or ~/ path of at most 16384 bytes without control or invisible formatting characters",
        );
    }
}

fn validate_colors(report: &mut ConfigValidationReport, table: &toml::Table) {
    let Some(colors) = table.get("colors").and_then(toml::Value::as_table) else {
        return;
    };
    let known: HashSet<&str> = ["foreground", "background", "cursor", "cursor_foreground"]
        .into_iter()
        .collect();
    for (key, value) in colors {
        let path = format!("colors.{key}");
        if !known.contains(key.as_str()) {
            report.warning(path, "unknown color key; it is preserved but ignored");
            continue;
        }
        let Some(color) = value.as_str() else {
            report.error(path, "must be a color string");
            continue;
        };
        if RGBA::parse(color).is_err() {
            report.error(path, "is not a valid GTK color");
        }
    }
}

fn validate_keybindings(report: &mut ConfigValidationReport, table: &toml::Table) {
    let Some(keybindings) = table.get("keybindings").and_then(toml::Value::as_table) else {
        return;
    };
    let mut known: HashSet<&str> = Action::all_actions()
        .into_iter()
        .filter_map(|action| action.config_key())
        .collect();
    known.extend(["toggle_ai_panel", "history_palette", "workflows_palette"]);
    let mut seen: HashMap<Chord, String> = HashMap::new();
    for (key, value) in keybindings {
        let path = format!("keybindings.{key}");
        if !known.contains(key.as_str()) {
            report.warning(path, "unknown action; the binding is ignored");
            continue;
        }
        // `false` removes a binding; the loader honors it, so it is valid.
        if value.as_bool() == Some(false) {
            continue;
        }
        let Some(binding) = value.as_str() else {
            report.error(path, "must be a shortcut string or false");
            continue;
        };
        // Unbind tokens ("", none, disabled, unbind) are valid values that
        // remove a binding rather than naming a shortcut.
        if is_unbind_token(binding) {
            continue;
        }
        match parse(binding) {
            Ok(chord) => {
                if let Some(previous) = seen.insert(chord, key.clone()) {
                    report.warning(
                        path,
                        format!("duplicates keybindings.{previous}; the later binding wins"),
                    );
                }
            }
            Err(_) => report.error(path, "is not a valid shortcut"),
        }
    }
}

fn validate_remote_text(
    report: &mut ConfigValidationReport,
    path: String,
    value: &str,
    allow_whitespace: bool,
    max_chars: usize,
) {
    if value.chars().any(char::is_control) {
        report.error(path.clone(), "must not contain control characters");
    }
    if crate::review_input::contains_visual_spoofing(value) {
        report.error(
            path.clone(),
            "must not contain invisible or direction-changing formatting",
        );
    }
    if !allow_whitespace && value.chars().any(char::is_whitespace) {
        report.error(path.clone(), "must not contain whitespace");
    }
    if value.chars().count() > max_chars {
        report.error(path, format!("must not exceed {max_chars} characters"));
    }
}

fn validate_remote_hosts(report: &mut ConfigValidationReport, table: &toml::Table) {
    let Some(hosts) = table.get("remote_hosts").and_then(toml::Value::as_array) else {
        return;
    };
    if hosts.len() > config::MAX_REMOTE_HOSTS {
        report.error(
            "remote_hosts",
            format!(
                "must not contain more than {} entries",
                config::MAX_REMOTE_HOSTS
            ),
        );
    }
    let known: HashSet<&str> = [
        "name",
        "host",
        "user",
        "docker",
        "deploy_artifact",
        "remote_shell",
        "session",
        "ssh_args",
        "login_shell",
        "multiplex",
        "deploy",
    ]
    .into_iter()
    .collect();
    let mut names = HashSet::new();
    for (index, value) in hosts.iter().take(config::MAX_REMOTE_HOSTS).enumerate() {
        let prefix = format!("remote_hosts[{index}]");
        let Some(host) = value.as_table() else {
            report.error(prefix, "must be a table");
            continue;
        };
        for key in host.keys() {
            if !known.contains(key.as_str()) {
                report.warning(
                    format!("{prefix}.{key}"),
                    "unknown remote-host key; it is ignored",
                );
            }
        }
        match host.get("host").and_then(toml::Value::as_str) {
            Some(value) if !value.trim().is_empty() => {
                validate_remote_text(report, format!("{prefix}.host"), value, false, 1_024);
                if value.starts_with('-') {
                    report.error(format!("{prefix}.host"), "must not begin with '-'");
                }
            }
            Some(_) => report.error(format!("{prefix}.host"), "must not be empty"),
            None => report.error(format!("{prefix}.host"), "is required and must be a string"),
        }
        for key in ["name", "user", "remote_shell", "session"] {
            if let Some(value) = host.get(key) {
                if let Some(value) = value.as_str() {
                    if value.trim().is_empty() {
                        report.error(format!("{prefix}.{key}"), "must not be empty");
                    } else {
                        let (allow_whitespace, max_chars) = match key {
                            "name" => (true, 256),
                            "remote_shell" => (true, config::MAX_REMOTE_HOST_FIELD_BYTES),
                            "session" => (true, 1_024),
                            _ => (false, 256),
                        };
                        validate_remote_text(
                            report,
                            format!("{prefix}.{key}"),
                            value,
                            allow_whitespace,
                            max_chars,
                        );
                        if key == "user" && value.contains('@') {
                            report.error(format!("{prefix}.user"), "must not contain '@'");
                        }
                    }
                } else {
                    report.error(format!("{prefix}.{key}"), "must be a string");
                }
            }
        }
        for key in ["login_shell", "multiplex", "docker"] {
            if let Some(value) = host.get(key) {
                if !value.is_bool() {
                    report.error(format!("{prefix}.{key}"), "must be a boolean");
                }
            }
        }
        if let Some(value) = host.get("deploy_artifact") {
            match value.as_str() {
                Some(text) if !text.trim().is_empty() => {
                    validate_remote_text(
                        report,
                        format!("{prefix}.deploy_artifact"),
                        text,
                        false,
                        config::MAX_REMOTE_HOST_FIELD_BYTES,
                    );
                    if !Path::new(text).is_absolute() {
                        report.error(
                            format!("{prefix}.deploy_artifact"),
                            "must be an absolute path",
                        );
                    }
                }
                Some(_) => report.error(format!("{prefix}.deploy_artifact"), "must not be empty"),
                None => report.error(
                    format!("{prefix}.deploy_artifact"),
                    "must be an absolute path string",
                ),
            }
        }
        if let Some(value) = host.get("deploy") {
            match value.as_str() {
                Some(text) if jterm_core::jsh_remote::Deploy::parse(text).is_some() => {}
                // Naming the accepted values matters more here than usual: the
                // difference between them is whether the destination's home
                // directory gets written to.
                _ => report.error(
                    format!("{prefix}.deploy"),
                    "must be \"off\", \"persist\", or \"incognito\"",
                ),
            }
        }
        if let Some(value) = host.get("ssh_args") {
            match value.as_array() {
                Some(arguments) if arguments.iter().all(toml::Value::is_str) => {
                    // Same numbers as the execution gate, which now uses
                    // forge's so one config.toml validates identically in both.
                    if arguments.len() > config::MAX_REMOTE_SSH_ARGS {
                        report.error(
                            format!("{prefix}.ssh_args"),
                            format!(
                                "must not contain more than {} arguments",
                                config::MAX_REMOTE_SSH_ARGS
                            ),
                        );
                    }
                    for (argument_index, argument) in arguments.iter().enumerate() {
                        validate_remote_text(
                            report,
                            format!("{prefix}.ssh_args[{argument_index}]"),
                            argument.as_str().unwrap_or_default(),
                            true,
                            config::MAX_REMOTE_HOST_FIELD_BYTES,
                        );
                    }
                }
                Some(_) => report.error(format!("{prefix}.ssh_args"), "must contain only strings"),
                None => report.error(format!("{prefix}.ssh_args"), "must be an array"),
            }
        }
        let effective_name = host
            .get("name")
            .and_then(toml::Value::as_str)
            .map(|name| ("name", name))
            .or_else(|| {
                host.get("host")
                    .and_then(toml::Value::as_str)
                    .map(|name| ("host", name))
            });
        if let Some((key, name)) = effective_name {
            if !name.trim().is_empty() && !names.insert(name.to_string()) {
                report.error(
                    format!("{prefix}.{key}"),
                    "must be unique because session restore uses it as the profile identifier",
                );
            }
        }
    }
}

fn validate_table(path: &Path, table: &toml::Table) -> ConfigValidationReport {
    let mut report = ConfigValidationReport::new(path, true);
    if let Some(value) = table.get("vim9") {
        if let Err(error) = value.clone().try_into::<jterm_core::vim9::Vim9UiConfig>() {
            report.error("vim9", error.to_string());
        }
    }
    let known: HashSet<&str> = [
        "vim9",
        "opacity",
        "scrollback",
        "font",
        "font_scale",
        "ui_font_scale",
        "ui_font_size",
        "theme",
        "colors",
        "keybindings",
        "shell",
        "startup_commands",
        "terminal_mode",
        "tab_placement",
        "sidebar_view",
        "jsh_update_check",
        "sidebar_visible",
        "agent_workspace_enabled",
        "sidebar_width",
        "tab_width",
        "max_visible_blocks",
        "lazy_load_threshold",
        "truncation_threshold_lines",
        "finished_block_viewport_rows",
        "finished_block_max_expanded_rows",
        "max_collapsed_output_lines",
        "virtual_scroll_margin",
        "command_history_enabled",
        "command_history_path",
        "command_history_max_entries",
        "block_history_path",
        "block_history_compress",
        "ui_font_size_absolute",
        "block_compact",
        "show_welcome_on_startup",
        "workspace_wallpaper",
        "wallpaper_animation",
        "welcome_theme",
        "eva_companion_enabled",
        "ascii_organism_enabled",
        "ascii_organism_care_enabled",
        "ascii_organism_motion",
        "allow_remote_clipboard_write",
        "ai_enabled",
        "ai_panel_visible",
        "ai_panel_width",
        "ai_provider",
        "ai_base_url",
        "ai_model",
        "ai_max_tokens",
        "ai_temperature",
        "ai_redact_secrets",
        "ai_stream",
        "ai_api_key_file",
        "agent_enabled",
        "agent_tasks_enabled",
        "ai_share_command_context",
        "agent_max_turns",
        "agent_auto_approve_readonly",
        "command_correction_enabled",
        "mouse_reporting_enabled",
        "focus_reporting_enabled",
        "scroll_reporting_enabled",
        "codex_smooth_scroll",
        "preserve_live_scrollback",
        "notify_long_blocks",
        "notify_long_block_threshold_ms",
        "bottom_bar",
        "click_moves_cursor",
        "remote_hosts",
    ]
    .into_iter()
    .collect();
    for key in table.keys() {
        if !known.contains(key.as_str()) {
            report.warning(
                key,
                "unknown key; it is preserved but ignored by this version",
            );
        }
    }

    for key in ["opacity", "font_scale", "ui_font_scale", "ui_font_size"] {
        check_type(&mut report, table, key, ExpectedType::Number);
    }
    for key in [
        "scrollback",
        "sidebar_width",
        "ai_panel_width",
        "tab_width",
        "max_visible_blocks",
        "lazy_load_threshold",
        "truncation_threshold_lines",
        "finished_block_viewport_rows",
        "finished_block_max_expanded_rows",
        "max_collapsed_output_lines",
        "virtual_scroll_margin",
        "command_history_max_entries",
        "ai_max_tokens",
        "agent_max_turns",
        "notify_long_block_threshold_ms",
    ] {
        check_type(&mut report, table, key, ExpectedType::Integer);
    }
    for key in [
        "font",
        "theme",
        "shell",
        "startup_commands",
        "terminal_mode",
        "tab_placement",
        "sidebar_view",
        "jsh_update_check",
        "command_history_path",
        "block_history_path",
        "ai_provider",
        "ai_base_url",
        "ai_api_key_file",
        "ai_model",
        "welcome_theme",
        "ascii_organism_motion",
    ] {
        check_type(&mut report, table, key, ExpectedType::String);
    }
    for key in [
        "command_history_enabled",
        "block_history_compress",
        "ui_font_size_absolute",
        "block_compact",
        "show_welcome_on_startup",
        "workspace_wallpaper",
        "wallpaper_animation",
        "allow_remote_clipboard_write",
        "sidebar_visible",
        "agent_workspace_enabled",
        "ai_enabled",
        "ai_panel_visible",
        "eva_companion_enabled",
        "ascii_organism_enabled",
        "ascii_organism_care_enabled",
        "ai_redact_secrets",
        "ai_stream",
        "agent_enabled",
        "agent_tasks_enabled",
        "ai_share_command_context",
        "agent_auto_approve_readonly",
        "command_correction_enabled",
        "mouse_reporting_enabled",
        "focus_reporting_enabled",
        "scroll_reporting_enabled",
        "codex_smooth_scroll",
        "preserve_live_scrollback",
        "notify_long_blocks",
        "bottom_bar",
        "click_moves_cursor",
    ] {
        check_type(&mut report, table, key, ExpectedType::Boolean);
    }
    if table
        .get("agent_auto_approve_readonly")
        .and_then(toml::Value::as_bool)
        == Some(true)
    {
        report.warning(
            "agent_auto_approve_readonly",
            "retired for safety; every Agent proposal requires explicit approval",
        );
    }
    check_type(&mut report, table, "colors", ExpectedType::Table);
    check_type(&mut report, table, "keybindings", ExpectedType::Table);
    check_type(&mut report, table, "remote_hosts", ExpectedType::Array);

    check_nonempty_string(&mut report, table, "font");
    check_nonempty_string(&mut report, table, "theme");
    check_nonempty_string(&mut report, table, "shell");
    check_nonempty_string(&mut report, table, "ai_provider");
    check_nonempty_string(&mut report, table, "ai_model");
    for (key, max_bytes) in [
        ("font", 1_024),
        ("theme", 64),
        ("shell", 16 * 1_024),
        (
            "startup_commands",
            jterm_core::review_input::MAX_REVIEW_INPUT_BYTES,
        ),
        ("terminal_mode", 64),
        ("tab_placement", 64),
        ("sidebar_view", 64),
        ("jsh_update_check", 64),
        ("ai_provider", 64),
        ("ai_model", 1_024),
        ("ascii_organism_motion", 64),
    ] {
        check_safe_text(&mut report, table, key, max_bytes);
    }
    check_absolute_path(&mut report, table, "shell");
    let mut themes = jterm_core::theme::Theme::available_themes();
    themes.extend(["default", "gruvbox-light"]);
    check_enum(&mut report, table, "theme", &themes);
    check_enum(
        &mut report,
        table,
        "terminal_mode",
        &["shell", "block", "unified", "chat", "vte"],
    );
    check_enum(
        &mut report,
        table,
        "ai_provider",
        &[
            "anthropic",
            "claude",
            "openai",
            "openai-compatible",
            "openai_compatible",
            "ollama",
        ],
    );
    check_enum(
        &mut report,
        table,
        "tab_placement",
        &["sidebar", "top", "topbar", "top_bar"],
    );
    check_enum(
        &mut report,
        table,
        "sidebar_view",
        &["tabs", "files", "file", "filetree", "file_tree"],
    );
    check_enum(
        &mut report,
        table,
        "welcome_theme",
        &crate::welcome_scene::WelcomeTheme::ALL.map(|theme| theme.as_str()),
    );
    check_enum(
        &mut report,
        table,
        "ascii_organism_motion",
        &["full", "calm", "static"],
    );
    check_enum(
        &mut report,
        table,
        "jsh_update_check",
        &[
            "startup", "launch", "always", "daily", "never", "off", "disabled",
        ],
    );
    check_absolute_or_home_path(&mut report, table, "command_history_path");
    check_absolute_or_home_path(&mut report, table, "block_history_path");
    check_absolute_or_home_path(&mut report, table, "ai_api_key_file");

    if let Some(url) = table.get("ai_base_url").and_then(toml::Value::as_str) {
        let provider = table
            .get("ai_provider")
            .and_then(toml::Value::as_str)
            .unwrap_or("anthropic");
        if !config::ai_base_url_is_safe(provider, url) {
            report.error(
                "ai_base_url",
                "must be a bounded absolute HTTPS URL without credentials or ambiguous components; plain HTTP is allowed only for a loopback Ollama endpoint",
            );
        }
    }

    check_number_range(&mut report, table, "opacity", 0.01, 1.0);
    check_number_range(&mut report, table, "font_scale", 0.1, 10.0);
    check_number_range(&mut report, table, "ui_font_scale", 0.1, 10.0);
    check_number_range(&mut report, table, "ui_font_size", 0.1, 10000.0);
    check_integer_range(&mut report, table, "scrollback", 0, 1_000_000);
    check_integer_range(&mut report, table, "sidebar_width", 120, 800);
    check_integer_range(&mut report, table, "ai_panel_width", 240, 1_200);
    check_integer_range(&mut report, table, "tab_width", 80, 480);
    check_integer_range(&mut report, table, "max_visible_blocks", 1, 100_000);
    check_integer_range(&mut report, table, "lazy_load_threshold", 1, 10_000_000);
    check_integer_range(
        &mut report,
        table,
        "truncation_threshold_lines",
        1,
        10_000_000,
    );
    check_integer_range(&mut report, table, "finished_block_viewport_rows", 3, 5_000);
    check_integer_range(
        &mut report,
        table,
        "finished_block_max_expanded_rows",
        3,
        5_000,
    );
    check_integer_range(
        &mut report,
        table,
        "max_collapsed_output_lines",
        1,
        1_000_000,
    );
    check_integer_range(&mut report, table, "virtual_scroll_margin", 0, 10_000);
    check_integer_range(
        &mut report,
        table,
        "command_history_max_entries",
        100,
        1_000_000,
    );
    check_integer_range(&mut report, table, "ai_max_tokens", 64, 32_768);
    check_integer_range(&mut report, table, "agent_max_turns", 1, 100);
    check_integer_range(
        &mut report,
        table,
        "notify_long_block_threshold_ms",
        0,
        i64::MAX,
    );

    if let (Some(viewport), Some(expanded)) = (
        table
            .get("finished_block_viewport_rows")
            .and_then(toml::Value::as_integer),
        table
            .get("finished_block_max_expanded_rows")
            .and_then(toml::Value::as_integer),
    ) {
        if expanded < viewport {
            report.warning(
                "finished_block_max_expanded_rows",
                "is below finished_block_viewport_rows; it will be clamped",
            );
        }
    }

    validate_colors(&mut report, table);
    validate_keybindings(&mut report, table);
    validate_remote_hosts(&mut report, table);
    report
}

fn validate_path_with_missing_policy(
    path: &Path,
    missing_is_error: bool,
) -> ConfigValidationReport {
    let bytes = match read_config_bytes(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            let mut report = ConfigValidationReport::new(path, false);
            if missing_is_error {
                report.error("config", "file does not exist");
            } else {
                report.warning(
                    "config",
                    "file does not exist; built-in defaults will be used",
                );
            }
            return report;
        }
        Err(_) => {
            let mut report = ConfigValidationReport::new(path, true);
            report.error("config", "file cannot be read");
            return report;
        }
    };
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(_) => {
            let mut report = ConfigValidationReport::new(path, true);
            report.error("config", "file is not valid UTF-8");
            return report;
        }
    };
    let table = match text.parse::<toml::Table>() {
        Ok(table) => table,
        Err(_) => {
            let mut report = ConfigValidationReport::new(path, true);
            report.error("config", "file is not valid TOML");
            return report;
        }
    };
    validate_table(path, &table)
}

pub(crate) fn validate_path(path: &Path) -> ConfigValidationReport {
    validate_path_with_missing_policy(path, false)
}

pub(crate) fn validate_current_config() -> ConfigValidationReport {
    validate_path(&config::config_file_path())
}

/// One bounded read supplies validation, values and the optimistic save
/// revision together. Never reopen the path between checking and applying it.
pub(crate) struct ConfigSnapshot {
    pub(crate) table: Option<toml::Table>,
    pub(crate) revision: ConfigRevision,
    pub(crate) validation: ConfigValidationReport,
}

pub(crate) fn read_validated_snapshot(path: &Path) -> Result<ConfigSnapshot, String> {
    let bytes = read_config_bytes(path).map_err(|error| format!("cannot read config: {error}"))?;
    let revision = revision_from_content(bytes.as_deref());
    let (table, validation) = match bytes.as_deref() {
        Some(bytes) => {
            let text = std::str::from_utf8(bytes).map_err(|_| "config is not valid UTF-8")?;
            let table = text
                .parse::<toml::Table>()
                .map_err(|_| "config is not valid TOML")?;
            let validation = validate_table(path, &table);
            if validation.errors() > 0 {
                return Err(format!(
                    "{} validation error(s). Run `anvil --check-config`.",
                    validation.errors()
                ));
            }
            (Some(table), validation)
        }
        None => {
            let mut validation = ConfigValidationReport::new(path, false);
            validation.warning(
                "config",
                "file does not exist; built-in defaults will be used",
            );
            (None, validation)
        }
    };
    Ok(ConfigSnapshot {
        table,
        revision,
        validation,
    })
}

fn print_validation_human(report: &ConfigValidationReport) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "anvil configuration check")?;
    writeln!(stdout, "path: {}\n", report.path)?;
    if report.issues.is_empty() {
        writeln!(stdout, "[ok   ] configuration is valid")?;
    } else {
        for issue in &report.issues {
            writeln!(
                stdout,
                "[{:<5}] {}: {}",
                issue.severity.label(),
                issue.key,
                issue.message
            )?;
        }
    }
    writeln!(
        stdout,
        "\nSummary: {} error(s), {} warning(s)",
        report.errors, report.warnings
    )
}

fn print_validation_json(report: &ConfigValidationReport) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, report).map_err(io::Error::other)?;
    writeln!(stdout)
}

pub(crate) fn run_check_path(path: &Path, format: ReportFormat) -> bool {
    let report = validate_path_with_missing_policy(path, true);
    let result = match format {
        ReportFormat::Human => print_validation_human(&report),
        ReportFormat::Json => print_validation_json(&report),
    };
    if let Err(error) = result {
        eprintln!("anvil: failed to write configuration report: {error}");
        return false;
    }
    report.healthy()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_visibility_survives_workspace_startup_save_and_restart() {
        for visible in [false, true] {
            let dir = temporary_directory("sidebar-startup-restart");
            let path = dir.join("config.toml");
            write_fixture(
                &path,
                format!("sidebar_visible = {visible}\nsidebar_width = 312\n").as_bytes(),
            );
            let snapshot = read_validated_snapshot(&path).unwrap();
            let (mut config, _, _) = config::load_config_from_table(snapshot.table.as_ref());
            config.prepare_workspace_startup(false, false);
            assert_eq!(config.sidebar_visible, visible);
            assert_eq!(config.sidebar_width, 312);
            // An unrelated save must not persist a forced-open startup value.
            save_config_to_path(&path, &config, Some(&snapshot.revision)).unwrap();
            let saved = read_validated_snapshot(&path).unwrap();
            let (mut restarted, _, _) = config::load_config_from_table(saved.table.as_ref());
            restarted.prepare_workspace_startup(false, false);
            assert_eq!(restarted.sidebar_visible, visible);
            assert_eq!(restarted.sidebar_width, 312);
            assert_eq!(saved.validation.errors(), 0);
            fs::remove_dir_all(dir).unwrap();
        }
        let mut safe = Config::safe_defaults();
        safe.prepare_workspace_startup(true, false);
        assert!(safe.sidebar_visible);
        assert_eq!(safe.terminal_mode, config::TerminalMode::Vte);
    }

    #[test]
    fn admitted_shared_shell_preserves_the_plain_workspace_mode() {
        let mut config = Config::safe_defaults();
        config.prepare_workspace_startup(false, true);
        assert_eq!(config.terminal_mode, config::TerminalMode::Vte);
        config.prepare_workspace_startup(false, false);
        assert_eq!(config.terminal_mode, config::TerminalMode::Block);
    }

    #[test]
    fn font_groups_save_and_restart_without_changing_the_other_group() {
        use crate::font_groups::{set_scale, FontGroup};
        for first in [FontGroup::Content, FontGroup::Ui] {
            let dir = temporary_directory("font-groups-restart");
            let path = dir.join("config.toml");
            let legacy = b"font = 'Monospace 16'\nfont_scale = 1.5\n[future]\nkeep = true\n";
            write_fixture(&path, legacy);
            let snapshot = read_validated_snapshot(&path).unwrap();
            let (mut config, _, _) = config::load_config_from_table(snapshot.table.as_ref());
            assert_eq!(config.font_desc, "Monospace 16");
            assert_eq!(config.default_font_scale, 1.5);
            assert_eq!(config.ui_font_scale, Some(1.0));
            assert_eq!(config.ui_font_size, Some(14.0));
            assert!(!config.ui_font_size_absolute);
            crate::font::freeze_ui_font(&mut config);
            let mut content = config.default_font_scale;
            let mut ui = config.ui_font_scale;
            set_scale(&mut content, &mut ui, first, 2.0);
            config.default_font_scale = content;
            config.ui_font_scale = ui;
            save_config_to_path(&path, &config, Some(&snapshot.revision)).unwrap();
            let saved = read_validated_snapshot(&path).unwrap();
            let (reloaded, _, _) = config::load_config_from_table(saved.table.as_ref());
            let expected = if first == FontGroup::Content {
                (2.0, Some(1.0))
            } else {
                (1.5, Some(2.0))
            };
            assert_eq!(
                (reloaded.default_font_scale, reloaded.ui_font_scale),
                expected
            );
            assert_eq!(reloaded.ui_font_size, Some(14.0));
            assert!(!reloaded.ui_font_size_absolute);
            let mut externally_edited = saved.table.clone().unwrap();
            externally_edited.insert("font".into(), toml::Value::String("Monospace 36px".into()));
            let (after_main_edit, _, _) = config::load_config_from_table(Some(&externally_edited));
            assert_eq!(after_main_edit.ui_font_size, Some(14.0));
            assert!(!after_main_edit.ui_font_size_absolute);
            assert_eq!(
                saved.table.as_ref().unwrap()["future"]["keep"].as_bool(),
                Some(true)
            );
            assert_eq!(saved.validation.errors(), 0);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn reload_snapshot_keeps_values_and_revision_together_after_path_changes() {
        let dir = temporary_directory("reload-snapshot");
        let path = dir.join("config.toml");
        let original = b"tab_width = 320\nstartup_commands = 'echo captured'\n";
        write_fixture(&path, original);
        let snapshot = read_validated_snapshot(&path).unwrap();
        assert_eq!(snapshot.revision, fingerprint(original));
        assert_eq!(snapshot.validation.errors(), 0);

        // Both an editor's replacement and a disappearing path used to make
        // reload apply bytes different from the ones it validated.
        for replacement in [
            Some(b"tab_width = 90\n".as_slice()),
            Some(b"invalid = ["),
            None,
        ] {
            match replacement {
                Some(bytes) => write_fixture(&path, bytes),
                None => fs::remove_file(&path).unwrap(),
            }
            let (loaded, _, _) = config::load_config_from_table(snapshot.table.as_ref());
            assert_eq!(loaded.tab_width, 320);
            assert_eq!(loaded.startup_commands.as_deref(), Some("echo captured"));
            assert_eq!(snapshot.revision, fingerprint(original));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reload_snapshot_rejects_invalid_input_and_accepts_missing_defaults() {
        let dir = temporary_directory("reload-invalid");
        let path = dir.join("config.toml");
        for invalid in [b"invalid = [".as_slice(), b"tab_width = 'wide'\n", b"\xff"] {
            write_fixture(&path, invalid);
            assert!(read_validated_snapshot(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
        fs::remove_file(&path).unwrap();
        let snapshot = read_validated_snapshot(&path).unwrap();
        assert_eq!(snapshot.revision, ConfigRevision::Missing);
        assert!(snapshot.table.is_none());
        assert_eq!(snapshot.validation.errors(), 0);
        assert_eq!(snapshot.validation.warnings(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reload_applies_only_the_captured_validated_table() {
        let source = include_str!("config_ops.rs");
        let reload = source
            .split("pub(crate) fn reload_config(")
            .nth(1)
            .unwrap()
            .split("#[allow(deprecated)]")
            .next()
            .unwrap();
        assert!(reload.contains("read_validated_snapshot("));
        assert!(reload.contains("load_config_from_table(snapshot.table.as_ref())"));
        assert!(!reload.contains("load_config()"));
        assert!(!reload.contains("current_revision()"));
        assert!(!reload.contains("validate_current_config()"));
    }

    #[test]
    fn terminal_launch_keeps_both_preferences_when_saving_settings() {
        use crate::config::TerminalMode;

        let mut config = config::load_safe_config().0;
        config.set_terminal_mode(TerminalMode::Chat);
        config.vim9.auto_gui = true;
        config.apply_terminal_launch();
        assert_eq!(config.terminal_mode, TerminalMode::Vte);
        assert!(!config.vim9.auto_gui);
        // Override the background independently of the preset name.
        config.background = "#fafafa".parse().unwrap();
        let mut expected = vec![("JTERM_VIM9_AUTO_GUI".to_string(), "0".to_string())];
        if !crate::host::is_flatpak() {
            expected.push(("JTERM_JVIDE_TUI".into(), "title-v1".into()));
            expected.push(("JTERM_JVIDE_BACKGROUND".into(), "light".into()));
        }
        assert_eq!(
            crate::vim9_ide::shell_environment(&["bash".into()], &config),
            expected
        );
        let mut table: toml::Table = "[vim9]\nauto_gui = true".parse().unwrap();
        apply_config_to_table(&config, &mut table);
        assert_eq!(table["terminal_mode"].as_str(), Some("chat"));
        assert_eq!(table["vim9"]["auto_gui"].as_bool(), Some(true));
    }

    #[test]
    fn runtime_fallback_keeps_the_configured_terminal_preference() {
        use config::TerminalMode;

        let mut config = config::load_safe_config().0;
        config.set_terminal_mode(TerminalMode::Vte);
        config.prepare_workspace_startup(false, false);
        assert_eq!(config.terminal_mode, TerminalMode::Block);
        let mut table = toml::Table::new();
        apply_config_to_table(&config, &mut table);
        assert_eq!(table["terminal_mode"].as_str(), Some("vte"));

        config.set_terminal_mode(TerminalMode::Block);
        apply_config_to_table(&config, &mut table);
        assert_eq!(table["terminal_mode"].as_str(), Some("block"));
    }

    #[test]
    fn chat_mode_is_valid_and_saved_as_chat() {
        let directory = temporary_directory("chat-mode");
        let path = directory.join("config.toml");
        let mut config = config::load_safe_config().0;
        config.terminal_mode = config::TerminalMode::Chat;
        save_config_to_path(&path, &config, Some(&ConfigRevision::Missing)).unwrap();
        let table = fs::read_to_string(&path)
            .unwrap()
            .parse::<toml::Table>()
            .unwrap();
        assert_eq!(
            table.get("terminal_mode").and_then(toml::Value::as_str),
            Some("chat")
        );
        assert!(validate_table(&path, &table).healthy());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validator_accepts_unified_terminal_mode() {
        let table = "terminal_mode = 'unified'\n"
            .parse::<toml::Table>()
            .unwrap();
        let report = validate_table(Path::new("config.toml"), &table);
        assert!(report.healthy(), "unexpected issues: {:?}", report.issues);
    }

    #[test]
    fn validator_explains_non_finite_numbers_and_unsafe_display_text() {
        let table = concat!(
            "opacity = nan\n",
            "font_scale = inf\n",
            "ui_font_scale = nan\n",
            "ui_font_size = inf\n",
            "font = 'Mono\u{202e}spoof'\n",
            "startup_commands = 'safe\u{200b}looking'\n",
        )
        .parse::<toml::Table>()
        .unwrap();
        let report = validate_table(Path::new("config.toml"), &table);

        for key in ["opacity", "font_scale", "ui_font_scale", "ui_font_size"] {
            assert!(report.issues.iter().any(|issue| {
                issue.key == key
                    && issue.severity == ConfigIssueSeverity::Warning
                    && issue.message.contains("finite")
            }));
        }
        for key in ["font", "startup_commands"] {
            assert!(report.issues.iter().any(|issue| {
                issue.key == key
                    && issue.severity == ConfigIssueSeverity::Error
                    && issue.message.contains("invisible")
            }));
        }
    }

    fn temporary_directory(label: &str) -> PathBuf {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;

        let nonce = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "anvil-config-store-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    /// Fixture files must stay owner-only even under a permissive umask: the
    /// production reader rejects group/other-writable configs.
    fn write_fixture(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) {
        fs::write(&path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn explicit_missing_config_is_an_error_but_default_discovery_is_a_warning() {
        let path = temporary_directory("missing-check").join("absent.toml");
        let explicit = validate_path_with_missing_policy(&path, true);
        assert!(!explicit.exists());
        assert_eq!(explicit.errors(), 1);
        assert!(!explicit.healthy());

        let discovered = validate_path(&path);
        assert!(!discovered.exists());
        assert_eq!(discovered.errors(), 0);
        assert_eq!(discovered.warnings(), 1);
        assert!(discovered.healthy());
    }

    #[test]
    fn validation_json_is_a_backward_compatible_forge_superset() {
        let warning_table = "ai_max_tokens = 1\n".parse::<toml::Table>().unwrap();
        let warning = validate_table(Path::new("config.toml"), &warning_table);
        assert!(
            warning.healthy(),
            "warnings must keep --check-config at exit 0"
        );
        let json = serde_json::to_value(&warning).unwrap();
        assert_eq!(json["exists"], true);
        assert_eq!(json["valid"], true);
        assert_eq!(json["issues"][0]["severity"], "warning");
        assert_eq!(json["issues"][0]["level"], "warning");
        assert_eq!(json["issues"][0]["key"], "ai_max_tokens");
        assert_eq!(json["issues"][0]["path"], "ai_max_tokens");

        let error_table = "ai_api_key_file = 'relative.key'\n"
            .parse::<toml::Table>()
            .unwrap();
        let error = validate_table(Path::new("config.toml"), &error_table);
        assert!(!error.healthy(), "errors must make --check-config exit 1");
        let json = serde_json::to_value(&error).unwrap();
        assert_eq!(json["exists"], true);
        assert_eq!(json["valid"], false);
        assert_eq!(json["issues"][0]["severity"], "error");
        assert_eq!(json["issues"][0]["level"], "error");
        assert_eq!(json["issues"][0]["key"], "ai_api_key_file");
        assert_eq!(json["issues"][0]["path"], "ai_api_key_file");
    }

    #[test]
    fn revisions_detect_external_changes() {
        let directory = temporary_directory("revision");
        let path = directory.join("config.toml");
        write_fixture(&path, "opacity = 0.5\n");
        let first = revision_at(&path).unwrap();
        write_fixture(&path, "opacity = 0.6\n");
        let second = revision_at(&path).unwrap();
        assert_ne!(first, second);
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn config_reads_reject_links_special_files_and_oversize_input() {
        use nix::sys::stat::Mode;
        use nix::unistd::mkfifo;
        use std::os::unix::fs::symlink;

        let directory = temporary_directory("safe-read");
        let victim = directory.join("victim.toml");
        let symbolic = directory.join("symbolic.toml");
        let hard = directory.join("hard.toml");
        let fifo = directory.join("fifo.toml");
        let oversized = directory.join("oversized.toml");
        write_fixture(&victim, b"opacity = 0.5\n");
        assert!(read_config_bytes(&victim).unwrap().is_some());

        symlink(&victim, &symbolic).unwrap();
        assert!(read_config_bytes(&symbolic).is_err());
        fs::hard_link(&victim, &hard).unwrap();
        assert!(read_config_bytes(&hard).is_err());
        mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        let started = Instant::now();
        assert!(read_config_bytes(&fifo).is_err());
        assert!(started.elapsed() < Duration::from_secs(1));

        fs::File::create(&oversized)
            .unwrap()
            .set_len(MAX_CONFIG_BYTES + 1)
            .unwrap();
        assert!(read_config_bytes(&oversized).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"opacity = 0.5\n");
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn config_reads_reject_group_or_other_write_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let directory = temporary_directory("safe-read-permissions");
        for (mode, accepted) in [(0o600, true), (0o644, true), (0o620, false), (0o666, false)] {
            let path = directory.join(format!("mode-{mode:o}.toml"));
            fs::write(&path, b"opacity = 0.5\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();

            if accepted {
                assert_eq!(
                    read_config_bytes(&path).unwrap().as_deref(),
                    Some(b"opacity = 0.5\n".as_slice()),
                    "mode {mode:o} should be readable"
                );
                assert!(
                    validate_path(&path).healthy(),
                    "mode {mode:o} should pass config validation"
                );
            } else {
                let error = read_config_bytes(&path).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                assert!(
                    error
                        .to_string()
                        .contains("must not be writable by group or other users"),
                    "unexpected error for mode {mode:o}: {error}"
                );
                let report = validate_path(&path);
                assert_eq!(report.errors(), 1);
                assert!(
                    !report.healthy(),
                    "mode {mode:o} must fail config validation"
                );
            }
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn config_lock_rejects_links_without_chmodding_their_targets() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let directory = temporary_directory("safe-lock");
        let config_path = directory.join("config.toml");
        let lock_path = lock_path_for(&config_path);
        let victim = directory.join("victim");
        fs::write(&victim, b"keep me").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o640)).unwrap();

        symlink(&victim, &lock_path).unwrap();
        assert!(ConfigFileLock::acquire(&config_path).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"keep me");
        assert_eq!(
            fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
            0o640
        );
        fs::remove_file(&lock_path).unwrap();

        fs::hard_link(&victim, &lock_path).unwrap();
        assert!(ConfigFileLock::acquire(&config_path).is_err());
        assert_eq!(
            fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
            0o640
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_writer_is_rejected_without_touching_disk() {
        let directory = temporary_directory("conflict");
        let path = directory.join("config.toml");
        write_fixture(&path, "opacity = 0.5\n");
        let expected = revision_at(&path).unwrap();
        write_fixture(&path, "opacity = 0.6\n");
        let config = config::load_config().0;
        let error = save_config_to_path(&path, &config, Some(&expected)).unwrap_err();
        assert!(error.is_conflict());
        assert_eq!(fs::read_to_string(&path).unwrap(), "opacity = 0.6\n");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ai_provider_settings_are_persisted_without_credentials() {
        let directory = temporary_directory("ai-provider");
        let path = directory.join("config.toml");
        let mut config = config::load_safe_config().0;
        config.ai_provider = "ollama".into();
        config.ai_base_url = "http://localhost:11434".into();
        config.ai_model = "qwen2.5-coder:7b".into();
        config.ai_max_tokens = 2_048;
        config.ai_redact_secrets = false;
        config.ai_stream = false;
        config.ai_panel_visible = true;
        config.ai_panel_width = 444;

        save_config_to_path(&path, &config, Some(&ConfigRevision::Missing)).unwrap();
        let contents = fs::read_to_string(&path).unwrap();
        let table = contents.parse::<toml::Table>().unwrap();
        assert_eq!(
            table.get("ai_provider").and_then(toml::Value::as_str),
            Some("ollama")
        );
        assert_eq!(
            table.get("ai_base_url").and_then(toml::Value::as_str),
            Some("http://localhost:11434")
        );
        assert_eq!(
            table.get("ai_model").and_then(toml::Value::as_str),
            Some("qwen2.5-coder:7b")
        );
        assert_eq!(
            table.get("ai_max_tokens").and_then(toml::Value::as_integer),
            Some(2_048)
        );
        assert_eq!(
            table
                .get("ai_redact_secrets")
                .and_then(toml::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            table.get("ai_stream").and_then(toml::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            table.get("ai_panel_visible").and_then(toml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            table
                .get("ai_panel_width")
                .and_then(toml::Value::as_integer),
            Some(444)
        );
        assert!(!contents.to_ascii_lowercase().contains("api_key"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn welcome_themes_round_trip_independently_of_the_terminal_palette() {
        use crate::welcome_scene::WelcomeTheme;

        let mut config = config::load_config_from_table(None).0;
        assert_eq!(config.welcome_theme, WelcomeTheme::Winter);
        assert!(config.workspace_wallpaper);
        assert!(config.wallpaper_animation);
        let mut table = toml::Table::new();
        for (i, theme) in WelcomeTheme::ALL.into_iter().enumerate() {
            config.wallpaper_animation = i % 2 == 0;
            config.welcome_theme = theme;
            config.workspace_wallpaper = theme != WelcomeTheme::Aura;
            apply_config_to_table(&config, &mut table);
            assert_eq!(table["welcome_theme"].as_str(), Some(theme.as_str()));
            assert_eq!(
                table["workspace_wallpaper"].as_bool(),
                Some(config.workspace_wallpaper)
            );
            assert_eq!(table["theme"].as_str(), Some(config.theme_name.as_str()));
            let report = validate_table(Path::new("config.toml"), &table);
            assert_eq!(report.errors(), 0);
            let (loaded, _, _) = config::load_config_from_table(Some(&table));
            assert_eq!(loaded.welcome_theme, theme);
            assert_eq!(loaded.workspace_wallpaper, config.workspace_wallpaper);
            assert_eq!(loaded.wallpaper_animation, config.wallpaper_animation);
        }
        for source in [
            "welcome_theme = 'fog'",
            "welcome_theme = 0",
            "workspace_wallpaper = 1",
            "wallpaper_animation = 1",
        ] {
            let invalid = source.parse().unwrap();
            assert_eq!(
                validate_table(Path::new("config.toml"), &invalid).errors(),
                1
            );
        }
    }

    #[test]
    fn ascii_organism_settings_are_persisted_and_validated() {
        let directory = temporary_directory("ascii-organism");
        let path = directory.join("config.toml");
        let mut config = config::load_safe_config().0;
        config.ascii_organism_enabled = true;
        assert!(!config.ascii_organism_care_enabled);
        config.ascii_organism_care_enabled = true;
        config.ascii_organism_motion = Some(config::OrganismMotion::Calm);
        save_config_to_path(&path, &config, Some(&ConfigRevision::Missing)).unwrap();
        let table = fs::read_to_string(&path)
            .unwrap()
            .parse::<toml::Table>()
            .unwrap();
        assert_eq!(
            table
                .get("ascii_organism_care_enabled")
                .and_then(toml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            table
                .get("ascii_organism_enabled")
                .and_then(toml::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            table
                .get("ascii_organism_motion")
                .and_then(toml::Value::as_str),
            Some("calm")
        );
        let invalid = "ascii_organism_motion = 'sleepy'\n"
            .parse::<toml::Table>()
            .unwrap();
        let report = validate_table(Path::new("config.toml"), &invalid);
        assert_eq!(report.errors(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    fn ssh_host() -> config::RemoteHost {
        config::RemoteHost {
            name: "staging".into(),
            host: "server.example.com".into(),
            user: Some("deploy".into()),
            docker: false,
            deploy_artifact: None,
            remote_shell: "jsh".into(),
            session: None,
            ssh_args: vec!["-p".into(), "22".into()],
            login_shell: true,
            multiplex: true,
            deploy: jterm_core::jsh_remote::Deploy::Persist,
        }
    }

    fn docker_host() -> config::RemoteHost {
        config::RemoteHost {
            name: "dev-container".into(),
            host: "dev-env".into(),
            user: None,
            docker: true,
            deploy_artifact: Some("/opt/jsh/jsh".into()),
            remote_shell: "jsh".into(),
            session: None,
            ssh_args: Vec::new(),
            login_shell: true,
            multiplex: true,
            deploy: jterm_core::jsh_remote::Deploy::Off,
        }
    }

    #[test]
    fn saving_writes_remote_hosts_into_a_file_that_lacked_the_key() {
        let directory = temporary_directory("remote-save");
        let path = directory.join("config.toml");
        write_fixture(&path, "opacity = 0.5\n");
        let expected = revision_at(&path).unwrap();
        let mut config = config::load_safe_config().0;
        config.remote_hosts = vec![ssh_host(), docker_host()];

        save_config_to_path(&path, &config, Some(&expected)).unwrap();
        let table = fs::read_to_string(&path)
            .unwrap()
            .parse::<toml::Table>()
            .unwrap();
        let written = toml::Value::Array(vec![
            config::remote_host_to_toml(&ssh_host()),
            config::remote_host_to_toml(&docker_host()),
        ]);
        assert_eq!(table.get("remote_hosts"), Some(&written));
        // The parser side of the round trip is covered in config.rs; here the
        // saved file has to come back clean through the schema validator.
        let report = validate_path(&path);
        assert_eq!(report.errors(), 0);
        assert_eq!(report.warnings(), 0);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn emptying_the_remote_host_list_persists_an_empty_array() {
        let directory = temporary_directory("remote-empty");
        let path = directory.join("config.toml");
        write_fixture(
            &path,
            "[[remote_hosts]]\nname = 'staging'\nhost = 'server.example.com'\n",
        );
        let expected = revision_at(&path).unwrap();
        let config = config::load_safe_config().0;
        assert!(config.remote_hosts.is_empty());

        save_config_to_path(&path, &config, Some(&expected)).unwrap();
        let table = fs::read_to_string(&path)
            .unwrap()
            .parse::<toml::Table>()
            .unwrap();
        assert_eq!(
            table.get("remote_hosts"),
            Some(&toml::Value::Array(Vec::new()))
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_fresh_config_with_no_remote_hosts_writes_no_key() {
        let directory = temporary_directory("remote-fresh");
        let path = directory.join("config.toml");
        let config = config::load_safe_config().0;

        save_config_to_path(&path, &config, Some(&ConfigRevision::Missing)).unwrap();
        let table = fs::read_to_string(&path)
            .unwrap()
            .parse::<toml::Table>()
            .unwrap();
        assert!(!table.contains_key("remote_hosts"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validation_knows_the_container_host_keys() {
        let directory = temporary_directory("remote-container");
        let path = directory.join("config.toml");
        write_fixture(
            &path,
            concat!(
                "[[remote_hosts]]\n",
                "name = 'dev'\n",
                "host = 'dev-env'\n",
                "docker = true\n",
                "deploy_artifact = '/opt/jsh/jsh'\n",
                "deploy = 'persist'\n",
            ),
        );
        let report = validate_path(&path);
        assert_eq!(report.errors(), 0);
        assert_eq!(report.warnings(), 0);

        // The parser rejects a relative artifact path; the validator has to
        // say so instead of skipping the host silently.
        write_fixture(
            &path,
            "[[remote_hosts]]\nhost = 'dev-env'\ndeploy_artifact = 'jsh'\n",
        );
        let report = validate_path(&path);
        assert_eq!(report.errors(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_edited_settings_preserve_the_config_and_both_backups() {
        let directory = temporary_directory("invalid-edited-settings");
        let path = directory.join("config.toml");
        let original = b"opacity = 0.5\n";
        let primary = backup_path_for(&path);
        let secondary = secondary_backup_path_for(&path);
        write_fixture(&path, original);
        write_fixture(&primary, "opacity = 0.4\n");
        write_fixture(&secondary, "opacity = 0.3\n");
        let expected = revision_at(&path).unwrap();

        for invalid_provider in [false, true] {
            let mut config = config::load_safe_config().0;
            if invalid_provider {
                config.ai_provider = "unsupported-provider".into();
            } else {
                config.ai_model.clear();
            }
            let error = save_config_to_path(&path, &config, Some(&expected)).unwrap_err();
            assert!(matches!(error, ConfigWriteError::InvalidConfig { .. }));
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(fs::read_to_string(&primary).unwrap(), "opacity = 0.4\n");
            assert_eq!(fs::read_to_string(&secondary).unwrap(), "opacity = 0.3\n");
            assert_eq!(revision_at(&path).unwrap(), expected);
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_edited_settings_do_not_create_a_new_config() {
        let directory = temporary_directory("invalid-new-settings");
        let path = directory.join("config.toml");
        let mut config = config::load_safe_config().0;
        config.ai_model.clear();

        let error =
            save_config_to_path(&path, &config, Some(&ConfigRevision::Missing)).unwrap_err();
        assert!(matches!(error, ConfigWriteError::InvalidConfig { .. }));
        assert!(!path.exists());
        assert!(!backup_path_for(&path).exists());
        assert!(!secondary_backup_path_for(&path).exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rendered_config_cannot_exceed_the_reader_budget() {
        let directory = temporary_directory("render-budget");
        let path = directory.join("config.toml");
        let original = b"opacity = 0.5\n";
        write_fixture(&path, original);
        let expected = revision_at(&path).unwrap();
        let mut config = config::load_safe_config().0;
        config.ai_model = "x".repeat(MAX_CONFIG_BYTES as usize);

        assert!(save_config_to_path(&path, &config, Some(&expected)).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!backup_path_for(&path).exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn lock_status_tracks_an_active_writer_and_clears_after_drop() {
        let directory = temporary_directory("lock");
        let path = directory.join("config.toml");
        let guard = ConfigFileLock::acquire(&path).unwrap();
        let lock_path = lock_path_for(&path);
        let observer = open_lock_file(&lock_path, true, true).unwrap();
        assert!(!try_lock_exclusive(&observer).unwrap());
        drop(observer);
        drop(guard);
        let observer = open_lock_file(&lock_path, true, true).unwrap();
        assert!(try_lock_exclusive(&observer).unwrap());
        unlock(&observer);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validation_reports_unknown_and_invalid_keys_without_values() {
        let directory = temporary_directory("validation");
        let path = directory.join("config.toml");
        write_fixture(
            &path,
            "opacity = 'secret-value'\nunknown_setting = 'also-secret'\n",
        );
        let report = validate_path(&path);
        assert_eq!(report.errors(), 1);
        assert_eq!(report.warnings(), 1);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("secret-value"));
        assert!(!json.contains("also-secret"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validation_rejects_unsafe_remote_fields_without_echoing_them() {
        let directory = temporary_directory("remote-validation");
        let path = directory.join("config.toml");
        write_fixture(
            &path,
            concat!(
                "[[remote_hosts]]\n",
                "name = 'staging\u{202e}hidden'\n",
                "host = '-ProxyCommand=secret'\n",
                "user = 'root@secret'\n",
                "remote_shell = ''\n",
                "session = \"prod\\tsecret\"\n",
                "ssh_args = [\"-p\", \"22\\tProxyCommand=secret\", \"safe\u{200b}hidden\"]\n",
            ),
        );
        let report = validate_path(&path);
        let json = serde_json::to_string(&report).unwrap();
        for key in [
            "remote_hosts[0].name",
            "remote_hosts[0].host",
            "remote_hosts[0].user",
            "remote_hosts[0].remote_shell",
            "remote_hosts[0].session",
            "remote_hosts[0].ssh_args[1]",
            "remote_hosts[0].ssh_args[2]",
        ] {
            assert!(json.contains(key), "missing validation issue for {key}");
        }
        assert!(report.issues.iter().any(|issue| {
            issue.key == "remote_hosts[0].name"
                && issue.message.contains("direction-changing formatting")
        }));
        assert!(report.issues.iter().any(|issue| {
            issue.key == "remote_hosts[0].ssh_args[2]" && issue.message.contains("invisible")
        }));
        assert!(!json.contains("ProxyCommand"));
        assert!(!json.contains("secret"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validation_rejects_more_than_the_shared_remote_host_limit() {
        let hosts = (0..config::MAX_REMOTE_HOSTS + 1)
            .map(|index| {
                let mut host = toml::Table::new();
                host.insert(
                    "host".to_string(),
                    toml::Value::String(format!("host-{index}.example")),
                );
                toml::Value::Table(host)
            })
            .collect();
        let mut table = toml::Table::new();
        table.insert("remote_hosts".to_string(), toml::Value::Array(hosts));

        let report = validate_table(Path::new("config.toml"), &table);
        assert!(report
            .issues
            .iter()
            .any(|issue| { issue.key == "remote_hosts" && issue.message.contains("128") }));
    }

    #[test]
    fn validation_names_the_accepted_deploy_modes() {
        // The error text is the whole point: the three modes differ in whether
        // the destination's home directory is written to, so a user who typed
        // one wrong needs to be told what the alternatives are.
        let deploy_report = |text: &str| {
            validate_table(
                Path::new("config.toml"),
                &text.parse::<toml::Table>().unwrap(),
            )
        };
        let report = deploy_report(concat!(
            "[[remote_hosts]]\n",
            "name = 'staging'\n",
            "host = 'server.example.com'\n",
            "deploy = 'incognito!'\n",
        ));
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("remote_hosts[0].deploy"), "{json}");
        assert!(json.contains("incognito"), "{json}");

        for mode in ["off", "persist", "incognito"] {
            let report = deploy_report(&format!(
                "[[remote_hosts]]\nname = 'staging'\nhost = 'server.example.com'\ndeploy = '{mode}'\n"
            ));
            let json = serde_json::to_string(&report).unwrap();
            assert!(!json.contains("deploy"), "{mode} was rejected: {json}");
        }

        // A non-string is refused too, rather than reaching Deploy::parse.
        let report = deploy_report(concat!(
            "[[remote_hosts]]\n",
            "name = 'staging'\n",
            "host = 'server.example.com'\n",
            "deploy = true\n",
        ));
        assert!(serde_json::to_string(&report)
            .unwrap()
            .contains("remote_hosts[0].deploy"));
    }

    #[test]
    fn validation_rejects_duplicate_remote_profile_names() {
        let table = concat!(
            "[[remote_hosts]]\n",
            "name = 'shared-name'\n",
            "host = 'first.example'\n",
            "\n",
            "[[remote_hosts]]\n",
            "name = 'shared-name'\n",
            "host = 'second.example'\n",
        )
        .parse::<toml::Table>()
        .unwrap();

        let report = validate_table(Path::new("config.toml"), &table);
        assert_eq!(report.errors(), 1);
        assert!(report.issues.iter().any(|issue| {
            issue.key == "remote_hosts[1].name" && issue.message.contains("profile identifier")
        }));

        let implicit = concat!(
            "[[remote_hosts]]\n",
            "host = 'same.example'\n",
            "\n",
            "[[remote_hosts]]\n",
            "host = 'same.example'\n",
        )
        .parse::<toml::Table>()
        .unwrap();
        let report = validate_table(Path::new("config.toml"), &implicit);
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.key == "remote_hosts[1].host"));
    }

    #[test]
    fn validation_checks_ai_provider_settings() {
        let table = "ai_provider = 'mystery'\nai_base_url = 'file:///tmp/model'\nai_model = ''\nai_max_tokens = 999999\nai_redact_secrets = 'yes'\n"
            .parse::<toml::Table>()
            .unwrap();
        let report = validate_table(Path::new("config.toml"), &table);
        for key in [
            "ai_provider",
            "ai_base_url",
            "ai_model",
            "ai_max_tokens",
            "ai_redact_secrets",
        ] {
            assert!(
                report.issues.iter().any(|issue| issue.key == key),
                "missing validation issue for {key}: {:?}",
                report.issues
            );
        }

        let aliases = "ai_provider = 'openai_compatible'\nai_base_url = 'https://localhost:8000/v1'\nai_model = 'local-model'\nai_max_tokens = 64\nai_redact_secrets = true\n"
            .parse::<toml::Table>()
            .unwrap();
        assert_eq!(
            validate_table(Path::new("config.toml"), &aliases).errors(),
            0
        );
    }

    #[test]
    fn validation_checks_jsh_update_policy_type_and_enum() {
        for value in [
            "startup", "launch", "always", "daily", "never", "off", "disabled",
        ] {
            let table = format!("jsh_update_check = '{value}'\n")
                .parse::<toml::Table>()
                .unwrap();
            assert_eq!(
                validate_table(Path::new("config.toml"), &table).errors(),
                0,
                "rejected {value:?}"
            );
        }
        for source in ["jsh_update_check = 'weekly'\n", "jsh_update_check = 1\n"] {
            let table = source.parse::<toml::Table>().unwrap();
            let report = validate_table(Path::new("config.toml"), &table);
            assert!(report
                .issues
                .iter()
                .any(|issue| issue.key == "jsh_update_check"));
            assert!(!report.healthy());
        }
    }

    #[test]
    fn validation_checks_ai_key_file_and_history_paths() {
        for source in [
            "ai_api_key_file = '/run/secrets/provider.key'\n",
            "ai_api_key_file = '~/.config/anvil/ai.key'\n",
            "command_history_path = '~/.local/state/anvil/history.jsonl'\n",
            "block_history_path = '/tmp/anvil-history.bin'\n",
        ] {
            let table = source.parse::<toml::Table>().unwrap();
            assert_eq!(
                validate_table(Path::new("config.toml"), &table).errors(),
                0,
                "rejected {source:?}"
            );
        }

        for (key, value) in [
            ("ai_api_key_file", "relative.key"),
            ("command_history_path", "relative-history.jsonl"),
            ("block_history_path", "~other/history.bin"),
            ("ai_api_key_file", "/tmp/key\u{202e}txt"),
        ] {
            let mut table = toml::Table::new();
            table.insert(key.into(), toml::Value::String(value.into()));
            let report = validate_table(Path::new("config.toml"), &table);
            assert!(
                report
                    .issues
                    .iter()
                    .any(|issue| issue.key == key && issue.severity == ConfigIssueSeverity::Error),
                "accepted {key}={value:?}: {:?}",
                report.issues
            );
        }

        let wrong_type = "ai_api_key_file = false\n".parse::<toml::Table>().unwrap();
        assert!(!validate_table(Path::new("config.toml"), &wrong_type).healthy());

        let mut oversized = toml::Table::new();
        oversized.insert(
            "ai_api_key_file".into(),
            toml::Value::String(format!("/tmp/{}", "x".repeat(16 * 1_024))),
        );
        assert!(!validate_table(Path::new("config.toml"), &oversized).healthy());
    }

    #[test]
    fn validation_enforces_provider_aware_ai_transport_security() {
        for source in [
            "ai_provider = 'openai-compatible'\nai_base_url = 'https://api.example.com/v1'\n",
            "ai_provider = 'ollama'\nai_base_url = 'http://localhost:11434'\n",
            "ai_provider = 'ollama'\nai_base_url = 'http://127.0.0.1:11434'\n",
            "ai_provider = 'ollama'\nai_base_url = 'http://[::1]:11434'\n",
        ] {
            let table = source.parse::<toml::Table>().unwrap();
            assert_eq!(
                validate_table(Path::new("config.toml"), &table).errors(),
                0,
                "rejected {source:?}"
            );
        }
        for url in [
            "http://127.0.0.1:8000/v1",
            "http://models.example.com:11434",
            "https://user:secret@example.com/v1",
            "https://example.com/v1?key=secret",
            "https://example.com/v1#fragment",
            "https://example.com\\@attacker.invalid/v1",
            "https:///missing-authority",
        ] {
            let table = format!("ai_provider = 'openai-compatible'\nai_base_url = {url:?}\n")
                .parse::<toml::Table>()
                .unwrap();
            let report = validate_table(Path::new("config.toml"), &table);
            assert!(report
                .issues
                .iter()
                .any(|issue| issue.key == "ai_base_url"
                    && issue.severity == ConfigIssueSeverity::Error));
        }
    }

    #[test]
    fn validation_checks_sidebar_visibility_and_agent_turn_cap() {
        let table = "sidebar_visible = 'yes'\nagent_max_turns = 101\n"
            .parse::<toml::Table>()
            .unwrap();
        let report = validate_table(Path::new("config.toml"), &table);
        for key in ["sidebar_visible", "agent_max_turns"] {
            assert!(
                report.issues.iter().any(|issue| issue.key == key),
                "missing validation issue for {key}: {:?}",
                report.issues
            );
        }
    }

    #[test]
    fn retired_agent_auto_approval_is_known_but_warned_when_enabled() {
        let table = "agent_auto_approve_readonly = true\n"
            .parse::<toml::Table>()
            .unwrap();
        let report = validate_table(Path::new("config.toml"), &table);
        assert_eq!(report.errors(), 0);
        assert!(report.issues.iter().any(|issue| {
            issue.key == "agent_auto_approve_readonly"
                && issue.message.contains("retired for safety")
        }));

        let mut normalized = table;
        apply_config_to_table(&Config::safe_defaults(), &mut normalized);
        assert_eq!(
            normalized
                .get("agent_auto_approve_readonly")
                .and_then(toml::Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn restore_uses_secondary_when_primary_is_invalid() {
        let directory = temporary_directory("restore");
        let path = directory.join("config.toml");
        write_fixture(&path, "not valid toml = [\n");
        write_fixture(backup_path_for(&path), "also invalid = [\n");
        write_fixture(secondary_backup_path_for(&path), "opacity = 0.7\n");
        let (source, _) = restore_backup_to_path(&path).unwrap();
        assert_eq!(source, secondary_backup_path_for(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), "opacity = 0.7\n");
        assert!(before_restore_path_for(&path).is_file());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn revision_debug_output_never_contains_configuration_bytes() {
        let revision = fingerprint(b"api_key = 'secret-value'");
        let debug = format!("{revision:?}");
        assert!(debug.contains("bytes"));
        assert!(!debug.contains("secret-value"));
    }

    #[test]
    fn rotating_backups_keep_the_previous_two_valid_versions() {
        let directory = temporary_directory("rotation");
        let path = directory.join("config.toml");
        fs::write(&path, "opacity = 0.4\n").unwrap();
        rotate_backups(&path, b"opacity = 0.4\n").unwrap();
        rotate_backups(&path, b"opacity = 0.5\n").unwrap();
        assert_eq!(
            fs::read_to_string(backup_path_for(&path)).unwrap(),
            "opacity = 0.5\n"
        );
        assert_eq!(
            fs::read_to_string(secondary_backup_path_for(&path)).unwrap(),
            "opacity = 0.4\n"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn directory_lock_survives_lock_entry_replacement() {
        let directory = temporary_directory("lock-replacement");
        let path = directory.join("config.toml");
        let guard = ConfigFileLock::acquire(&path).unwrap();
        let lock_path = lock_path_for(&path);
        fs::rename(&lock_path, lock_path.with_extension("old")).unwrap();

        let contender = path.clone();
        let error = std::thread::spawn(move || {
            ConfigFileLock::acquire_with_timeout(&contender, Duration::from_millis(30))
                .err()
                .expect("replacing the lock entry must not bypass the directory lock")
        })
        .join()
        .unwrap();
        assert!(matches!(error, ConfigWriteError::Locked { .. }));
        drop(guard);
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_primary_backup_falls_back_to_valid_secondary() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let directory = temporary_directory("restore-unreadable-primary");
        let path = directory.join("config.toml");
        write_fixture(&path, "not valid toml = [\n");
        let primary = backup_path_for(&path);
        let primary_name = CString::new(primary.as_os_str().as_bytes()).unwrap();
        // SAFETY: primary_name is a live NUL-terminated pathname for this call.
        assert_eq!(
            unsafe { nix::libc::mkfifo(primary_name.as_ptr(), 0o600) },
            0
        );
        write_fixture(secondary_backup_path_for(&path), "opacity = 0.7\n");

        let (source, _) = restore_backup_to_path(&path).unwrap();
        assert_eq!(source, secondary_backup_path_for(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), "opacity = 0.7\n");
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saves_reject_unsafe_parent_entries_without_write_through() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = temporary_directory("unsafe-parent");
        let victim = root.join("victim");
        fs::create_dir(&victim).unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o755)).unwrap();
        let linked = root.join("linked");
        symlink(&victim, &linked).unwrap();
        let config = config::load_safe_config().0;
        assert!(save_config_to_path(
            &linked.join("config.toml"),
            &config,
            Some(&ConfigRevision::Missing)
        )
        .is_err());
        assert!(!victim.join("config.toml").exists());

        let writable = root.join("world-writable");
        fs::create_dir(&writable).unwrap();
        fs::set_permissions(&writable, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(save_config_to_path(
            &writable.join("config.toml"),
            &config,
            Some(&ConfigRevision::Missing)
        )
        .is_err());
        assert!(!writable.join("config.toml").exists());
        assert_eq!(
            fs::metadata(&writable).unwrap().permissions().mode() & 0o777,
            0o777
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn documented_example_passes_schema_validation() {
        let table = include_str!("../config.toml.example")
            .parse::<toml::Table>()
            .unwrap();
        let report = validate_table(Path::new("config.toml"), &table);
        assert_eq!(report.errors(), 0);
        // Warnings too, not just errors. An unknown key is only a warning, so
        // asserting errors alone let the example — and the validator's own
        // known-key set — drift apart from what the parser actually reads.
        assert_eq!(report.warnings(), 0, "example produced warnings");
    }

    /// Every key the example documents must be one the validator recognizes,
    /// and every boolean the parser honours must be type-checked. Both lists
    /// are hand-maintained, and a key that falls out of either is reported to
    /// the user as "unknown ... ignored by this version" while still taking
    /// effect — which is worse than silence for a consent gate.
    #[test]
    fn keys_the_parser_honours_are_neither_unknown_nor_untyped() {
        for key in ["agent_tasks_enabled", "ai_share_command_context"] {
            let mut table = toml::Table::new();
            table.insert(key.to_string(), toml::Value::Boolean(true));
            let report = validate_table(Path::new("config.toml"), &table);
            assert_eq!(report.warnings(), 0, "{key} is reported as unknown");

            let mut wrong = toml::Table::new();
            wrong.insert(key.to_string(), toml::Value::String("true".into()));
            let report = validate_table(Path::new("config.toml"), &wrong);
            assert!(report.errors() > 0, "{key} accepts a string as a boolean");
        }
    }
}

#[cfg(test)]
mod agent_workspace_visibility_tests {
    use super::*;
    #[test]
    fn hidden_workspace_preference_is_written_without_overwriting_sidebar_width() {
        let mut config = Config::safe_defaults();
        config.agent_workspace_enabled = false;
        config.sidebar_width = 312;
        let mut table = toml::Table::new();
        apply_config_to_table(&config, &mut table);
        assert_eq!(
            table
                .get("agent_workspace_enabled")
                .and_then(toml::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            table.get("sidebar_width").and_then(toml::Value::as_integer),
            Some(312)
        );
    }
}
