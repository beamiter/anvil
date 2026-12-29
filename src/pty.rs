//! Owned PTY: fork+exec a shell on a fresh pseudo-terminal, then stream its
//! output to the GTK main thread via an eventfd-signaled mpsc channel. Ported
//! from forge — the block view drives its own PTY (rather than vte4's) so it can
//! intercept the raw stream for OSC 133 block detection.

use crate::child_env;
use crate::process::{ChildLifecycle, EscalationPolicy, ReapOwner};
use crate::pty_input;
use crate::pty_pair::openpty_cloexec;
use gtk::glib;
use jterm_core::exit_status::{ExitTail, PtyExit};
use nix::libc;
use nix::pty::OpenptyResult;
use nix::unistd::{self, ForkResult, Pid};
use relm4::gtk;
use std::collections::VecDeque;
use std::ffi::{CString, OsStr};
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};

#[cfg(anvil_shared_terminal)]
use jterm_gtk_view::PtyEvent as PtyMsg;

#[cfg(not(anvil_shared_terminal))]
enum PtyMsg {
    Data(Vec<u8>),
    Exit(PtyExit),
}

pub struct OwnedPty {
    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    shared_session: Option<jterm_gtk_view::PreparedPtySession>,
    master: Arc<std::sync::Mutex<Option<OwnedFd>>>,
    /// A bounded, non-blocking userspace queue keeps kernel PTY backpressure
    /// away from GTK without letting a query storm grow memory indefinitely.
    input_tx: Option<FdWriter>,
    child_lifecycle: Arc<ChildLifecycle>,
    guard: Arc<crate::gtk_process::Guard>,
    /// Host-bridged shells live in another PID namespace, so their foreground
    /// process-group number cannot be compared with this local child PID.
    foreground_identity_available: bool,
    /// Immutable, non-secret launch diagnostic. Never used as execution authority.
    agent_launch_limitation: Option<crate::agent_capability::AgentExecutionLimitation>,
    reader_cancelled: Arc<AtomicBool>,
    /// Linux wakeup for a reader blocked on an idle PTY. `None` means eventfd
    /// creation failed (or this is not Linux), so the reader retains its 50 ms
    /// cancellation polling fallback.
    reader_cancel_eventfd: Option<Arc<OwnedFd>>,
    /// The shared outgoing-write filter. Holds the "a frame this app opened is
    /// still open" state across `write_bytes` calls, so a body that arrives as
    /// its own write still has paste markers removed instead of being waved
    /// through. A mutex rather than an atomic because the guard's decision and
    /// its state update have to be one step per chunk, in write order.
    input_guard: std::sync::Mutex<pty_input::InputGuard>,
    /// Mirrors the shell's DECSET 2004 state observed on the PTY output stream.
    /// At an interactive prompt this lets insertion-only multiline input be
    /// wrapped safely instead of executing one command per line.
    shell_bracketed_paste: Arc<AtomicBool>,
    /// One-shot secret delivered to the interactive shell through an inherited
    /// pipe descriptor. The token itself is never placed in argv or the
    /// environment, and the bundled integration closes the descriptor before
    /// any user command can inherit it.
    shell_integration_token: Option<String>,
    /// Slave end of the bare PTY pair used by dispatch tests. Holding it open
    /// keeps protocol replies writable and gives tests a drain point.
    #[cfg(test)]
    test_slave: Option<OwnedFd>,
    /// Recorded foreground answer for a bare test PTY, which has no session to
    /// answer the real `tcgetpgrp` probe.
    #[cfg(test)]
    test_foreground: Option<bool>,
    /// Recorded foreground process group for a bare test PTY (0 = unknown).
    #[cfg(test)]
    test_foreground_group: std::sync::atomic::AtomicI32,
}

#[cfg(all(target_os = "linux", any(test, not(anvil_shared_terminal))))]
fn move_fd_above_stdio(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > libc::STDERR_FILENO {
        return Ok(fd);
    }
    // SAFETY: the source is an owned, live descriptor. The duplicate is the
    // first free descriptor at or above 3 and remains CLOEXEC until the child
    // explicitly admits only the read end across exec.
    let duplicated = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if duplicated < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl returned a new descriptor owned by this process.
    Ok(unsafe { OwnedFd::from_raw_fd(duplicated) })
}

#[cfg(all(target_os = "linux", anvil_shared_terminal))]
fn shell_token_channel() -> io::Result<Option<(String, OwnedFd, OwnedFd)>> {
    Ok(jterm_gtk_view::ShellIdentityChannel::allocate()?
        .map(jterm_gtk_view::ShellIdentityChannel::into_parts))
}

#[cfg(all(target_os = "linux", not(anvil_shared_terminal)))]
fn shell_token_channel() -> io::Result<Option<(String, OwnedFd, OwnedFd)>> {
    let mut random = [0_u8; 16];
    // SAFETY: `random` is writable for the exact supplied length.
    let read = unsafe {
        libc::getrandom(
            random.as_mut_ptr().cast(),
            random.len(),
            libc::GRND_NONBLOCK,
        )
    };
    if read != random.len() as isize {
        // Entropy temporarily being unavailable disables Agent execution; it
        // must never fall back to a predictable token.
        return Ok(None);
    }
    let mut token = String::with_capacity(random.len() * 2);
    for byte in random {
        use std::fmt::Write as _;
        let _ = write!(token, "{byte:02x}");
    }

    let mut fds = [-1; 2];
    // SAFETY: `fds` points to two writable integers. Both ends start CLOEXEC;
    // only the child-side read end is deliberately opened across exec later.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 returned two fresh descriptors. Take ownership of both
    // before either fallible duplicate, so an error cannot leak the other end.
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    let read_fd = move_fd_above_stdio(read_fd)?;
    let write_fd = move_fd_above_stdio(write_fd)?;
    Ok(Some((token, read_fd, write_fd)))
}

#[cfg(not(target_os = "linux"))]
fn shell_token_channel() -> io::Result<Option<(String, OwnedFd, OwnedFd)>> {
    Ok(None)
}

// Raw GLib FFI for g_unix_fd_add_full (not exposed by glib-rs 0.22).
// This source replaces the permanent 8 ms polling timer on Linux: GTK sleeps
// while the PTY is idle and is woken only when the reader enqueues a message.
#[cfg(target_os = "linux")]
extern "C" {
    fn g_unix_fd_add_full(
        priority: i32,
        fd: i32,
        condition: u32,
        function: extern "C" fn(fd: i32, condition: u32, user_data: *mut std::ffi::c_void) -> i32,
        user_data: *mut std::ffi::c_void,
        notify: extern "C" fn(data: *mut std::ffi::c_void),
    ) -> u32;
}

#[cfg(target_os = "linux")]
const G_IO_IN: u32 = 1;
#[cfg(target_os = "linux")]
const G_PRIORITY_DEFAULT_IDLE: i32 = 200;

#[cfg(target_os = "linux")]
struct FdWatchData<F: FnMut() -> bool> {
    callback: F,
}

#[cfg(target_os = "linux")]
extern "C" fn fd_watch_callback<F: FnMut() -> bool>(
    _fd: i32,
    _condition: u32,
    user_data: *mut std::ffi::c_void,
) -> i32 {
    // SAFETY: `unix_fd_add_local` passes a live `FdWatchData<F>` allocation
    // and GLib serializes this local source on the owning main context.
    let data = unsafe { &mut *(user_data as *mut FdWatchData<F>) };
    i32::from((data.callback)())
}

#[cfg(target_os = "linux")]
extern "C" fn fd_watch_destroy<F: FnMut() -> bool>(user_data: *mut std::ffi::c_void) {
    // SAFETY: GLib invokes the destroy notifier once for the allocation handed
    // to `g_unix_fd_add_full` below.
    unsafe {
        drop(Box::from_raw(user_data as *mut FdWatchData<F>));
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn unix_fd_add_local<F: FnMut() -> bool + 'static>(fd: RawFd, func: F) {
    let data = Box::new(FdWatchData { callback: func });
    let ptr = Box::into_raw(data) as *mut std::ffi::c_void;
    // SAFETY: `fd` remains owned by the callback, and `ptr` remains owned by
    // GLib until it invokes `fd_watch_destroy`.
    unsafe {
        g_unix_fd_add_full(
            G_PRIORITY_DEFAULT_IDLE,
            fd,
            G_IO_IN,
            fd_watch_callback::<F>,
            ptr,
            fd_watch_destroy::<F>,
        );
    }
}

const READER_CANCEL_FALLBACK_POLL_MS: i32 = 50;

#[derive(Debug)]
enum ReaderPoll {
    PtyReady,
    Cancelled,
    TimedOut,
    /// The cancel descriptor could not be watched. The caller must discard it
    /// and continue with the bounded polling fallback instead of stopping the
    /// otherwise healthy PTY reader.
    CancelUnavailable(io::Error),
}

#[cfg(target_os = "linux")]
fn create_reader_cancel_eventfd() -> Option<Arc<OwnedFd>> {
    // SAFETY: eventfd returns a fresh descriptor on success; ownership moves
    // immediately into OwnedFd. Nonblocking keeps kill/Drop unable to stall.
    let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if raw < 0 {
        log::warn!(
            "PTY reader cancel eventfd unavailable; using {} ms polling: {}",
            READER_CANCEL_FALLBACK_POLL_MS,
            io::Error::last_os_error()
        );
        return None;
    }
    // SAFETY: `raw` is a fresh successful eventfd result owned by this process.
    Some(Arc::new(unsafe { OwnedFd::from_raw_fd(raw) }))
}

#[cfg(not(target_os = "linux"))]
fn create_reader_cancel_eventfd() -> Option<Arc<OwnedFd>> {
    None
}

/// Wait until the PTY can be read or teardown requests reader cancellation.
///
/// Poll the parent at least every 200 ms even if a background job holds the
/// slave open. Without a cancel fd preserve the 50 ms cancellation bound. PTY
/// HUP/ERR are reported as readable so the following `read` observes EOF/EIO;
/// an invalid PTY fd remains a real reader failure.
fn poll_pty_or_reader_cancel(pty_fd: RawFd, cancel_fd: Option<RawFd>) -> io::Result<ReaderPoll> {
    loop {
        let mut ready = [
            libc::pollfd {
                fd: pty_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel_fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let has_cancel_fd = cancel_fd.is_some();
        let descriptor_count: libc::nfds_t = if has_cancel_fd { 2 } else { 1 };
        let timeout = if has_cancel_fd {
            200
        } else {
            READER_CANCEL_FALLBACK_POLL_MS
        };
        // SAFETY: `ready` contains `descriptor_count` initialized pollfd values
        // and remains writable for the duration of this blocking call.
        let polled = unsafe { libc::poll(ready.as_mut_ptr(), descriptor_count, timeout) };
        if polled < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return if has_cancel_fd {
                Ok(ReaderPoll::CancelUnavailable(error))
            } else {
                Err(error)
            };
        }
        if polled == 0 {
            return Ok(ReaderPoll::TimedOut);
        }

        if has_cancel_fd {
            let cancel_events = ready[1].revents;
            if cancel_events & libc::POLLIN != 0 {
                return Ok(ReaderPoll::Cancelled);
            }
            if cancel_events & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Ok(ReaderPoll::CancelUnavailable(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("cancel eventfd poll failure: revents={cancel_events:#x}"),
                )));
            }
        }

        let pty_events = ready[0].revents;
        if pty_events & libc::POLLNVAL != 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "PTY reader descriptor became invalid",
            ));
        }
        if pty_events & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0 {
            return Ok(ReaderPoll::PtyReady);
        }
        // A signal or platform-specific event may produce no relevant bits.
        // Rebuild pollfd values so stale revents can never leak into a retry.
    }
}

fn request_reader_cancel(cancelled: &AtomicBool, cancel_eventfd: Option<&OwnedFd>) {
    cancelled.store(true, Ordering::Release);
    #[cfg(target_os = "linux")]
    if let Some(cancel_eventfd) = cancel_eventfd {
        if let Err(error) = signal_eventfd(cancel_eventfd.as_raw_fd()) {
            log::warn!("could not wake PTY reader cancellation poll: {error}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cancel_eventfd;
}

/// Process exactly one bounded chunk per GLib dispatch. Even at idle priority,
/// one callback must return quickly enough for GTK to run input/layout sources.
/// Eight 256 KiB chunks used to keep the main thread inside VTE feeding for
/// long stretches, so mouse clicks appeared to do nothing while keyboard tab
/// shortcuts occasionally slipped through.
#[cfg(not(anvil_shared_terminal))]
const MAX_MESSAGES_PER_DISPATCH: usize = 1;
/// Bound queued PTY data and let the kernel PTY apply normal backpressure to a
/// runaway producer. An unbounded channel can otherwise grow indefinitely while
/// GTK consumes output more slowly than the child writes it.
const PTY_QUEUE_CAPACITY: usize = 8;
/// Maximum bytes delivered in one main-thread callback. Reserving the complete
/// bound once avoids geometric reallocations when a repaint arrives in several
/// immediately-readable writes (and avoids the old 36 KiB over-allocation when
/// the first read already filled the 32 KiB buffer).
const PTY_READ_CHUNK_BYTES: usize = 32 * 1024;
/// Wall-clock a reader thread may spend merging follow-up reads into one
/// delivered chunk. Bounds reader dwell for a producer that never stops being
/// readable; the byte cap above is what ends the loop for everything else.
const PTY_COALESCE_BUDGET: std::time::Duration = std::time::Duration::from_millis(2);
/// Pace the fallback timer transport, which has no readiness signal of its own
/// and would otherwise spin. The eventfd transport re-arms itself at idle
/// priority instead — see `rearm_dispatch`.
const PTY_DISPATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(8);
const FD_WRITER_MAX_QUEUED_BYTES: usize = 4 * 1024 * 1024;
const FD_WRITER_MAX_MESSAGES: usize = 256;
pub(crate) const FD_WRITER_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Write a complete byte slice to a blocking fd, retrying interrupted and
/// partial writes. This must run only on a background writer thread: a full
/// PTY buffer is allowed to backpressure that worker, never GTK's main loop.
pub(crate) fn write_all_fd(fd: RawFd, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let written = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if written > 0 {
            data = &data[written as usize..];
            continue;
        }
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "PTY write returned zero",
            ));
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
    Ok(())
}

struct FdWriterQueue {
    messages: VecDeque<Vec<u8>>,
    bytes: usize,
    /// Display-proof invalidation only: one increment per nonempty admitted
    /// message or successful immediate action, never per worker retry. This
    /// is not proof of kernel delivery or command/input authorization.
    admission_sequence: u64,
    // Protected by the same mutex as dequeue/admission. Queued-byte capacity
    // intentionally excludes this message, but optional actions must not.
    in_flight: bool,
    closed: bool,
}

struct FdWriterShared {
    queue: Mutex<FdWriterQueue>,
    ready: Condvar,
    senders: AtomicUsize,
    cancelled: AtomicBool,
    cancellable: bool,
    #[cfg(test)]
    finished: AtomicBool,
}

pub(crate) struct FdWriter {
    shared: Arc<FdWriterShared>,
}

#[derive(Debug)]
pub(crate) struct FdWriterSendError {
    len: usize,
    reason: &'static str,
}

impl FdWriterSendError {
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

impl std::fmt::Display for FdWriterSendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} ({} bytes)", self.reason, self.len)
    }
}

#[cfg(all(anvil_shared_terminal, target_os = "linux"))]
fn shared_write_error(error: jterm_gtk_view::WriteError, len: usize) -> FdWriterSendError {
    use jterm_gtk_view::WriteError;
    let reason = match error {
        WriteError::Full { .. } => "PTY writer queue safety limit reached",
        WriteError::TooLarge { .. } => "PTY write exceeds the per-message safety limit",
        WriteError::Closed => "PTY writer is closed",
    };
    FdWriterSendError { len, reason }
}

impl Clone for FdWriter {
    fn clone(&self) -> Self {
        self.shared.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl Drop for FdWriter {
    fn drop(&mut self) {
        if self.shared.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            if self.shared.cancellable {
                self.cancel();
                return;
            }
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.closed = true;
            self.shared.ready.notify_one();
        }
    }
}

impl FdWriter {
    /// A display proof can only start at an idle transport boundary. Merely
    /// comparing counters would miss previously admitted typeahead whose tail
    /// is still in flight. Busy locks and exhausted counters fail closed.
    fn display_idle_input_stamp(&self) -> Option<u64> {
        let queue = self.shared.queue.try_lock().ok()?;
        (!queue.closed
            && !self.shared.cancelled.load(Ordering::Acquire)
            && !queue.in_flight
            && queue.messages.is_empty()
            && queue.bytes == 0
            && queue.admission_sequence != u64::MAX)
            .then_some(queue.admission_sequence)
    }

    /// Stop admission and discard unsent input. The worker owns its descriptor
    /// until it observes cancellation; this does not synchronously join it.
    fn cancel(&self) {
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.shared.cancelled.store(true, Ordering::Release);
        queue.closed = true;
        queue.messages.clear();
        queue.bytes = 0;
        self.shared.ready.notify_one();
    }

    /// Optional Chat actions never enter the asynchronous FIFO. The queue
    /// mutex serializes this one syscall with admission, dequeue, in-flight
    /// completion and cancellation. A busy lock also fails closed on GTK.
    fn try_dispatch_byte(
        &self,
        fd: RawFd,
        byte: u8,
        target_is_current: impl FnOnce() -> bool,
    ) -> Result<(), FdWriterSendError> {
        let refused = |reason| FdWriterSendError { len: 1, reason };
        let mut queue = self
            .shared
            .queue
            .try_lock()
            .map_err(|_| refused("PTY writer is busy"))?;
        if queue.closed || self.shared.cancelled.load(Ordering::Acquire) {
            return Err(refused("PTY writer is closed"));
        }
        if queue.in_flight || !queue.messages.is_empty() {
            return Err(refused("PTY writer has queued or in-flight input"));
        }
        // Do not change file flags here. OwnedPty already owns a nonblocking
        // master; the separate legacy VTE bridge remains a blocking FIFO.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || flags & libc::O_NONBLOCK == 0 || !self.shared.cancellable {
            return Err(refused("optional action requires a nonblocking PTY"));
        }
        if !target_is_current() {
            return Err(refused("optional action target changed"));
        }
        // Exactly one byte, exactly one syscall: no partial protocol, polling,
        // queue insertion or retry can deliver an action to a later command.
        let result = write_optional_byte_once(byte, |bytes| {
            let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
            if written < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(written as usize)
            }
        });
        if result.is_ok() {
            queue.admission_sequence = queue.admission_sequence.saturating_add(1);
        }
        drop(queue);
        result
    }

    pub(crate) fn send(&self, data: Vec<u8>) -> Result<(), FdWriterSendError> {
        let len = data.len();
        if len == 0 {
            return Ok(());
        }
        if len > FD_WRITER_MAX_MESSAGE_BYTES {
            return Err(FdWriterSendError {
                len,
                reason: "PTY write exceeds the per-message safety limit",
            });
        }
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.closed || self.shared.cancelled.load(Ordering::Acquire) {
            return Err(FdWriterSendError {
                len,
                reason: "PTY writer is closed",
            });
        }
        if queue.messages.len() >= FD_WRITER_MAX_MESSAGES
            || queue.bytes.saturating_add(len) > FD_WRITER_MAX_QUEUED_BYTES
        {
            return Err(FdWriterSendError {
                len,
                reason: "PTY writer queue safety limit reached",
            });
        }
        queue.bytes += len;
        queue.messages.push_back(data);
        queue.admission_sequence = queue.admission_sequence.saturating_add(1);
        drop(queue);
        self.shared.ready.notify_one();
        Ok(())
    }
}

fn write_optional_byte_once(
    byte: u8,
    write: impl FnOnce(&[u8]) -> io::Result<usize>,
) -> Result<(), FdWriterSendError> {
    match write(&[byte]) {
        Ok(1) => Ok(()),
        _ => Err(FdWriterSendError {
            len: 1,
            reason: "optional action was not immediately written",
        }),
    }
}

/// Start an ordered, bounded, non-UI-blocking writer for a duplicated PTY
/// descriptor. Overload rejects a whole message instead of retaining
/// unbounded input or partially enqueueing it.
pub(crate) fn spawn_fd_writer(fd: OwnedFd, thread_name: &'static str) -> io::Result<FdWriter> {
    spawn_fd_writer_inner(fd, thread_name, false)
}

/// Only OwnedPty uses this mode: its reader tolerates the shared O_NONBLOCK
/// flag. The separate legacy VTE bridge retains its existing blocking mode.
fn spawn_cancellable_fd_writer(fd: OwnedFd, thread_name: &'static str) -> io::Result<FdWriter> {
    // SAFETY: fd is live and owned. File-status flags are shared with the
    // original master and reader duplicates, but not with the slave/stdin.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    spawn_fd_writer_inner(fd, thread_name, true)
}

const WRITER_CANCEL_POLL_MS: i32 = 50;

/// `false` means cancellation discarded the remaining tail. Never replay a
/// prefix already written, and never block in a syscall on this path.
fn write_cancellable_with(
    mut data: &[u8],
    cancelled: &AtomicBool,
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
    mut wait: impl FnMut() -> io::Result<()>,
) -> io::Result<bool> {
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        if data.is_empty() {
            return Ok(true);
        }
        match write(data) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "PTY write returned zero",
                ));
            }
            Ok(count) => data = &data[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if cancelled.load(Ordering::Acquire) {
                    return Ok(false);
                }
                match wait() {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error) => return Err(error),
        }
    }
}

fn write_all_fd_cancellable(fd: RawFd, data: &[u8], cancelled: &AtomicBool) -> io::Result<bool> {
    write_cancellable_with(
        data,
        cancelled,
        |remaining| {
            // SAFETY: caller owns a nonblocking fd; remaining is readable.
            let count = unsafe { libc::write(fd, remaining.as_ptr().cast(), remaining.len()) };
            if count < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(count as usize)
            }
        },
        || {
            let mut ready = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // Bound sleep, not thread scheduling or a synchronous join.
            let polled = unsafe { libc::poll(&mut ready, 1, WRITER_CANCEL_POLL_MS) };
            if polled < 0 {
                return Err(io::Error::last_os_error());
            }
            if ready.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "PTY writer poll failed",
                ));
            }
            Ok(())
        },
    )
}

fn spawn_fd_writer_inner(
    fd: OwnedFd,
    thread_name: &'static str,
    cancellable: bool,
) -> io::Result<FdWriter> {
    let shared = Arc::new(FdWriterShared {
        queue: Mutex::new(FdWriterQueue {
            messages: VecDeque::new(),
            bytes: 0,
            admission_sequence: 0,
            in_flight: false,
            closed: false,
        }),
        ready: Condvar::new(),
        senders: AtomicUsize::new(1),
        cancelled: AtomicBool::new(false),
        cancellable,
        #[cfg(test)]
        finished: AtomicBool::new(false),
    });
    let worker_shared = shared.clone();
    std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            loop {
                let data = {
                    let mut queue = worker_shared
                        .queue
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    while queue.messages.is_empty() && !queue.closed {
                        queue = worker_shared
                            .ready
                            .wait(queue)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                    }
                    let Some(data) = queue.messages.pop_front() else {
                        break;
                    };
                    queue.bytes = queue.bytes.saturating_sub(data.len());
                    queue.in_flight = true;
                    data
                };
                let result = if cancellable {
                    write_all_fd_cancellable(fd.as_raw_fd(), &data, &worker_shared.cancelled)
                } else {
                    write_all_fd(fd.as_raw_fd(), &data).map(|()| true)
                };
                // No empty-queue gap: the direct action path observes busy
                // until the worker has finished every byte of this message.
                {
                    let mut queue = worker_shared
                        .queue
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    queue.in_flight = false;
                    if !matches!(result, Ok(true)) {
                        queue.closed = true;
                        queue.messages.clear();
                        queue.bytes = 0;
                    }
                }
                match result {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(error) => {
                        if !worker_shared.cancelled.load(Ordering::Acquire) {
                            log::warn!("{thread_name} stopped: {error}");
                        }
                        break;
                    }
                }
            }
            drop(fd);
            #[cfg(test)]
            worker_shared.finished.store(true, Ordering::Release);
        })?;
    Ok(FdWriter { shared })
}

/// anvil's child-environment policy for a directly exec'd shell.
///
/// `less_default` is the one opinion this repo asserts: `LESS=R` keeps colored
/// git output, keeps the interactive pager even for a short `git log`, and lets
/// less use the alternate screen so pager content stays ephemeral. (Git would
/// otherwise default it to `FRX`, where `F` quits for short output and `X`
/// disables the alternate screen.) Locale rewriting and `LS_COLORS` stay off:
/// anvil draws UTF-8 either way and has never set colour defaults, so turning
/// them on here would override variables the user chose deliberately.
fn child_environment_options() -> child_env::ChildEnv<'static> {
    child_env::ChildEnv {
        less_default: Some("R"),
        ..child_env::ChildEnv::from_identity()
    }
}

#[cfg(target_os = "linux")]
pub(crate) const GRAPHICS_TERM_PROGRAM: (&str, &str) = ("TERM_PROGRAM", "anvil-kitty");

#[cfg(target_os = "linux")]
pub(crate) const GRAPHICS_CHILD_ENV: [(&str, &str); 4] = {
    let [term, vte, color] = jterm_gtk_view::INTERACTIVE_CHILD_ENV;
    [term, vte, color, GRAPHICS_TERM_PROGRAM]
};

/// anvil's policy for the PTY boundary net.
///
/// `strip_controls` stays off here: the boundary sees every keystroke and every
/// escape sequence this app answers a query with, and stripping controls there
/// would eat the input it exists to protect. Marker removal is unconditional
/// inside [`pty_input::InputGuard`] regardless of this policy — that is the part
/// that stops an injected `ESC[201~` from ending a frame early. `FirstLineOnly`
/// preserves anvil's existing fallback for unframed multiline input.
fn boundary_policy() -> pty_input::PastePolicy {
    pty_input::PastePolicy {
        unbracketed_multiline: pty_input::UnbracketedMultiline::FirstLineOnly,
        strip_controls: false,
        submit: false,
    }
}

/// Apply the shared PTY boundary policy and materialize the result for the
/// writer queue. The current exact-pinned core handles marker removal and the
/// independent multiline policy in one pass; feeding an owned rewrite through
/// the guard a second time would incorrectly reinterpret its generated frame.
fn filter_boundary_input(
    guard: &mut pty_input::InputGuard,
    data: &[u8],
    modes: pty_input::PasteModes,
    policy: pty_input::PastePolicy,
) -> Vec<u8> {
    guard.filter(data, modes, policy).into_owned()
}

fn filter_and_admit_input(
    guard: &mut pty_input::InputGuard,
    writer: &FdWriter,
    data: &[u8],
    modes: pty_input::PasteModes,
) -> Result<(), FdWriterSendError> {
    filter_and_admit_input_with(guard, writer, data, modes, |_, _| ())
}

/// Filter one outgoing chunk and admit it to the writer queue as one step.
/// The caller holds the guard lock for the whole operation, so two writers
/// cannot interleave filter/send into out-of-order frames, and a rejected
/// write rolls the guard back: queue admission is the commit point, and an
/// opener/closer whose bytes never reached the shell must not alter how the
/// next independent write is sanitized.
fn filter_and_admit_input_with<T>(
    guard: &mut pty_input::InputGuard,
    writer: &FdWriter,
    data: &[u8],
    modes: pty_input::PasteModes,
    observe: impl FnOnce(&[u8], bool) -> T,
) -> Result<T, FdWriterSendError> {
    filter_and_queue_input(guard, data, modes, observe, |bytes| writer.send(bytes))
}

fn filter_and_queue_input<T>(
    guard: &mut pty_input::InputGuard,
    data: &[u8],
    modes: pty_input::PasteModes,
    observe: impl FnOnce(&[u8], bool) -> T,
    enqueue: impl FnOnce(Vec<u8>) -> Result<(), FdWriterSendError>,
) -> Result<T, FdWriterSendError> {
    // Core's `InputGuard` exposes its frame state but no setter, so a rollback
    // reconstructs an equivalent guard from the one-bit state.
    let before_in_frame = guard.in_frame();
    let safe_data = filter_boundary_input(guard, data, modes, boundary_policy());
    if safe_data.is_empty() {
        // No bytes crossed the boundary, so no frame transition did either.
        *guard = input_guard_with_frame(before_in_frame);
        return Ok(observe(&[], before_in_frame));
    }
    let observed = observe(&safe_data, before_in_frame);
    let result = enqueue(safe_data);
    if result.is_err() {
        *guard = input_guard_with_frame(before_in_frame);
    }
    result.map(|()| observed)
}

/// Rebuild an `InputGuard` with the given frame state. Filtering an opener
/// through a fresh guard is the one public transition into `in_frame`.
fn input_guard_with_frame(in_frame: bool) -> pty_input::InputGuard {
    let mut guard = pty_input::InputGuard::new();
    if in_frame {
        let _ = guard.filter(
            pty_input::PASTE_START,
            pty_input::PasteModes { bracketed: true },
            boundary_policy(),
        );
        debug_assert!(guard.in_frame());
    }
    guard
}

/// Kill and reap a freshly forked child that no [`ChildLifecycle`] could be
/// built for.
///
/// This is the one window where a raw `kill` is still the right tool: the
/// child has just been forked and nobody has reaped it, so its pid cannot have
/// been reused, and the very failure being handled is that
/// `ChildLifecycle::new` could not open a reference to it (a full descriptor
/// table, in practice). Every other teardown path goes through the lifecycle.
fn kill_and_reap_unreferenced_child(child: Pid) {
    let pid = child.as_raw();
    unsafe {
        if libc::getpgid(pid) == pid {
            libc::kill(-pid, libc::SIGKILL);
        }
        libc::kill(pid, libc::SIGKILL);
    }
    while let Err(nix::errno::Errno::EINTR) = nix::sys::wait::waitpid(child, None) {}
}

impl OwnedPty {
    fn close_master_fd(&self) {
        if let Ok(mut guard) = self.master.lock() {
            guard.take();
        }
    }

    pub fn spawn(argv: &[&str], cwd: Option<&str>, env_extra: &[(&str, &str)]) -> io::Result<Self> {
        Self::spawn_inner(argv, cwd, env_extra, false, false)
    }

    /// Spawn a shell with an optional private shell-integration token channel.
    /// Host-bridged/Flatpak children deliberately never receive this channel:
    /// the descriptor cannot cross that process boundary with equivalent
    /// ownership guarantees, so Agent execution remains fail-closed there.
    pub(crate) fn spawn_with_shell_token(
        argv: &[&str],
        cwd: Option<&str>,
        env_extra: &[(&str, &str)],
        enable_shell_token: bool,
    ) -> io::Result<Self> {
        Self::spawn_inner(argv, cwd, env_extra, enable_shell_token, false)
    }

    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    pub(crate) fn spawn_shared(
        argv: &[&str],
        cwd: Option<&str>,
        env_extra: &[(&str, &str)],
        enable_shell_token: bool,
    ) -> io::Result<Self> {
        let mut environment = env_extra.to_vec();
        environment.extend(GRAPHICS_CHILD_ENV);
        Self::spawn_inner(argv, cwd, &environment, enable_shell_token, true)
    }

    #[cfg(anvil_shared_terminal)]
    pub(crate) fn uses_shared_session(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.shared_session.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    #[cfg(anvil_shared_terminal)]
    pub(crate) fn foreground_is_codex(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.shared_session {
            return session.foreground_is_codex();
        }
        false
    }

    fn spawn_inner(
        argv: &[&str],
        cwd: Option<&str>,
        env_extra: &[(&str, &str)],
        enable_shell_token: bool,
        use_shared_session: bool,
    ) -> io::Result<Self> {
        #[cfg(not(all(anvil_shared_terminal, target_os = "linux")))]
        let _ = use_shared_session;
        let argv_owned: Vec<String> = argv.iter().map(|value| (*value).to_string()).collect();
        let argv_owned = crate::agent_cli::inline_argv(&argv_owned);
        let host_bridge = crate::host::is_flatpak();
        let sanitized_extra: Vec<(&str, &str)> = env_extra
            .iter()
            .copied()
            .filter(|(name, _)| {
                !matches!(
                    *name,
                    "ANVIL_SHELL_INTEGRATION_FD" | "ANVIL_SHELL_INTEGRATION_TOKEN"
                )
            })
            .collect();
        let effective_cwd = cwd.filter(|directory| {
            let usable = crate::host::working_directory_available(directory);
            if !usable {
                log::warn!("PTY working directory is unavailable; using the application directory");
            }
            usable
        });
        let executable_argv = crate::host::wrap_argv(&argv_owned, effective_cwd, &sanitized_extra);
        if executable_argv.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty PTY argv",
            ));
        }

        // Prepare every allocation that exec needs before fork. GTK processes
        // are multi-threaded; panicking or allocating Rust strings in the child
        // can deadlock on a lock held by a thread that no longer exists there.
        let c_argv = executable_argv
            .iter()
            .map(|argument| {
                CString::new(argument.as_bytes()).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "PTY command contains an embedded NUL byte",
                    )
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let child_cwd = if host_bridge { None } else { effective_cwd };
        let c_cwd = child_cwd
            .map(|directory| {
                CString::new(directory.as_bytes()).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "PTY working directory contains an embedded NUL byte",
                    )
                })
            })
            .transpose()?;

        // Block mode is anvil's default and libvte never spawns the child here
        // (it is handed a foreign PTY master), so nothing else injects the
        // terminal identity: before this, the child got `TERM` and no
        // `COLORTERM`, and bat/delta/lazygit fell back to 256 colours.
        //
        // `env_extra` goes in as the overlay's `extra` when we exec directly. In
        // Flatpak mode `crate::host::wrap_argv` has already turned it into
        // `flatpak-spawn --env=` arguments for the host child, so passing it here
        // as well would set it in the sandbox process too.
        let bridged_extra: &[(&str, &str)] = if host_bridge { &[] } else { &sanitized_extra };
        // Strict frozen variant: the block comes from the launch-time snapshot
        // `main` captured, never from the live GTK-mutated process environment.
        let mut c_environment = crate::agent_cli::environment(child_env::envp_from_captured(
            &child_environment_options(),
            bridged_extra,
        )?);
        if !host_bridge && crate::terminal_vim::interactive_child(&argv_owned) {
            crate::terminal_vim::detach_parent(&mut c_environment, bridged_extra, |entry| {
                entry.as_bytes()
            });
        }
        let token_channel = if host_bridge || !enable_shell_token {
            None
        } else {
            shell_token_channel()?
        };
        let agent_launch_limitation = crate::agent_capability::launch_limitation(
            host_bridge,
            enable_shell_token,
            cfg!(target_os = "linux"),
            token_channel.is_some(),
        );
        // Neither caller-supplied spelling is authoritative. The public token
        // spelling is never used at all; the fd spelling is reconstructed from
        // the owned descriptor immediately below.
        c_environment.retain(|entry| {
            !entry.as_bytes().starts_with(b"ANVIL_SHELL_INTEGRATION_FD=")
                && !entry
                    .as_bytes()
                    .starts_with(b"ANVIL_SHELL_INTEGRATION_TOKEN=")
        });
        if let Some((_, read_fd, _)) = token_channel.as_ref() {
            c_environment.push(
                CString::new(format!(
                    "ANVIL_SHELL_INTEGRATION_FD={}",
                    read_fd.as_raw_fd()
                ))
                .expect("numeric shell integration descriptor contains no NUL"),
            );
        }
        // Resolve against the PATH the *child* will run with: read it out of
        // the frozen block just built, not the live process environment, which
        // frontend setup may have changed since the capture.
        let child_path = c_environment.iter().find_map(|entry| {
            entry
                .to_bytes()
                .strip_prefix(b"PATH=")
                .map(OsStr::from_bytes)
        });
        let executable_path =
            crate::host::resolve_executable(&executable_argv[0], child_path, child_cwd)?;
        let c_executable = CString::new(executable_path.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "resolved PTY executable contains an embedded NUL byte",
            )
        })?;
        // `nix::unistd::execvpe` constructs these pointer arrays internally.
        // Build them here instead so the post-fork child does not allocate.
        let mut c_argv_ptrs = c_argv
            .iter()
            .map(|argument| argument.as_ptr())
            .collect::<Vec<_>>();
        c_argv_ptrs.push(std::ptr::null());
        let mut c_environment_ptrs = c_environment
            .iter()
            .map(|entry| entry.as_ptr())
            .collect::<Vec<_>>();
        c_environment_ptrs.push(std::ptr::null());

        let token_read_fd = token_channel
            .as_ref()
            .map(|(_, fd, _)| fd.as_raw_fd())
            .unwrap_or(-1);
        let token_write_fd = token_channel
            .as_ref()
            .map(|(_, _, fd)| fd.as_raw_fd())
            .unwrap_or(-1);

        let initial_size = nix::pty::Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let OpenptyResult { master, slave } = openpty_cloexec(Some(&initial_size))?;

        #[cfg(all(target_os = "linux", anvil_shared_terminal))]
        let startup_status = token_channel
            .as_ref()
            .map(|_| jterm_gtk_view::startup_status::channel())
            .transpose()?;
        #[cfg(all(target_os = "linux", anvil_shared_terminal))]
        let exec_barrier = startup_status
            .is_none()
            .then(crate::gtk_process::exec_barrier)
            .transpose()?;
        #[cfg(not(all(target_os = "linux", anvil_shared_terminal)))]
        let exec_barrier = Some(crate::gtk_process::exec_barrier()?);
        match unsafe { unistd::fork() } {
            Ok(ForkResult::Child) => {
                #[cfg(all(target_os = "linux", anvil_shared_terminal))]
                if let Some((reader, _)) = &startup_status {
                    // SAFETY: this is the forked copy of the parent's reader.
                    unsafe { libc::close(reader.as_raw_fd()) };
                }
                macro_rules! child_startup_failed {
                    ($stage:ident, $code:literal) => {{
                        #[cfg(all(target_os = "linux", anvil_shared_terminal))]
                        if let Some((_, writer)) = &startup_status {
                            writer.report_and_exit(
                                jterm_gtk_view::startup_status::StartupStage::$stage,
                                *libc::__errno_location(),
                                $code,
                            );
                        }
                        libc::_exit($code);
                    }};
                }

                drop(master);
                if token_write_fd >= 0 {
                    // SAFETY: this is the child-side copy of a live pipe end.
                    unsafe { libc::close(token_write_fd) };
                }
                let slave_fd = slave.into_raw_fd();
                unsafe {
                    // A graphical launcher can inherit a shell's background
                    // signal policy. Restore job control only in the child.
                    if !jterm_core::native_pty_launch::reset_terminal_signals() {
                        child_startup_failed!(Signals, 126);
                    }
                    if libc::setsid() < 0 {
                        child_startup_failed!(Session, 126);
                    }
                    if libc::ioctl(slave_fd, libc::TIOCSCTTY, 0) < 0 {
                        child_startup_failed!(Terminal, 126);
                    }
                    if libc::dup2(slave_fd, 0) < 0
                        || libc::dup2(slave_fd, 1) < 0
                        || libc::dup2(slave_fd, 2) < 0
                    {
                        child_startup_failed!(StandardStreams, 126);
                    }
                    // dup2(oldfd, oldfd) is a no-op and therefore does not
                    // clear FD_CLOEXEC. Explicitly keep all three standard
                    // streams alive across exec even if openpty returned one
                    // of those descriptor numbers as the slave.
                    for fd in [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO] {
                        let flags = libc::fcntl(fd, libc::F_GETFD);
                        if flags < 0
                            || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                        {
                            child_startup_failed!(StandardStreams, 126);
                        }
                    }
                    if slave_fd > libc::STDERR_FILENO {
                        libc::close(slave_fd);
                    }
                    if token_read_fd >= 0 && libc::fcntl(token_read_fd, libc::F_SETFD, 0) < 0 {
                        child_startup_failed!(ShellIdentity, 126);
                    }
                }

                if let Some(directory) = c_cwd.as_ref() {
                    unsafe {
                        // The directory was checked before fork. If it vanished
                        // in the small race window, retain the application
                        // directory instead of killing the restored pane.
                        libc::chdir(directory.as_ptr());
                    }
                }
                unsafe {
                    #[cfg(all(target_os = "linux", anvil_shared_terminal))]
                    if let Some((_, writer)) = &startup_status {
                        writer.execve(&c_executable, &c_argv_ptrs, &c_environment_ptrs);
                    }
                    libc::execve(
                        c_executable.as_ptr(),
                        c_argv_ptrs.as_ptr(),
                        c_environment_ptrs.as_ptr(),
                    );
                    libc::_exit(127);
                }
            }
            Ok(ForkResult::Parent { child }) => {
                let mut startup = Ok(());
                if let Some((reader, writer)) = exec_barrier {
                    startup = crate::gtk_process::wait_exec_barrier(reader, writer);
                }
                #[cfg(all(target_os = "linux", anvil_shared_terminal))]
                if let Some((reader, writer)) = startup_status {
                    drop(writer);
                    startup = reader
                        .wait(std::time::Duration::from_secs(15))
                        .map_err(io::Error::from);
                }
                if let Err(error) = startup {
                    kill_and_reap_unreferenced_child(child);
                    return Err(error);
                }
                let shell_integration_token =
                    if let Some((token, read_fd, write_fd)) = token_channel {
                        drop(read_fd);
                        let mut writer = std::fs::File::from(write_fd);
                        if writer
                            .write_all(format!("{token}\n").as_bytes())
                            .and_then(|()| writer.flush())
                            .is_err()
                        {
                            drop(master);
                            drop(slave);
                            kill_and_reap_unreferenced_child(child);
                            return Err(io::Error::new(
                                io::ErrorKind::BrokenPipe,
                                "could not deliver the shell integration token",
                            ));
                        }
                        Some(token)
                    } else {
                        None
                    };
                drop(slave);
                // Take ownership of the child's termination path first: from
                // here on every failure below can tear it down through the
                // lifecycle instead of an unverified pid.
                let child_lifecycle = match ChildLifecycle::new(child.as_raw(), ReapOwner::Ours) {
                    Ok(lifecycle) => lifecycle,
                    Err(error) => {
                        drop(master);
                        kill_and_reap_unreferenced_child(child);
                        return Err(error);
                    }
                };
                let guard = crate::gtk_process::Guard::capture(
                    child.as_raw(),
                    Some(executable_path.as_path()),
                );
                #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
                let (master, shared_session) = if use_shared_session {
                    let reap = Arc::clone(&guard);
                    let session = jterm_gtk_view::PreparedPtySession::start(
                        master,
                        Arc::clone(&child_lifecycle),
                        EscalationPolicy::SESSION_DRAIN,
                        move |child| reap.poll_reap(child),
                        FD_WRITER_MAX_QUEUED_BYTES,
                        FD_WRITER_MAX_MESSAGES,
                    )?;
                    (None, Some(session))
                } else {
                    (Some(master), None)
                };
                #[cfg(not(all(anvil_shared_terminal, target_os = "linux")))]
                let master = Some(master);
                let input_tx = if let Some(fd) = &master {
                    match fd
                        .try_clone()
                        .and_then(|fd| spawn_cancellable_fd_writer(fd, "anvil-pty-writer"))
                    {
                        Ok(tx) => Some(tx),
                        Err(error) => {
                            drop(master);
                            child_lifecycle.force_kill_and_reap();
                            return Err(error);
                        }
                    }
                } else {
                    None
                };
                let reader_cancel_eventfd =
                    master.as_ref().and_then(|_| create_reader_cancel_eventfd());
                Ok(OwnedPty {
                    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
                    shared_session,
                    master: Arc::new(std::sync::Mutex::new(master)),
                    input_tx,
                    guard,
                    child_lifecycle,
                    foreground_identity_available: !host_bridge,
                    agent_launch_limitation,
                    reader_cancelled: Arc::new(AtomicBool::new(false)),
                    reader_cancel_eventfd,
                    input_guard: std::sync::Mutex::new(pty_input::InputGuard::new()),
                    shell_bracketed_paste: Arc::new(AtomicBool::new(false)),
                    shell_integration_token,
                    #[cfg(test)]
                    test_slave: None,
                    #[cfg(test)]
                    test_foreground: None,
                    #[cfg(test)]
                    test_foreground_group: std::sync::atomic::AtomicI32::new(0),
                })
            }
            Err(e) => Err(io::Error::other(e)),
        }
    }

    pub fn pid_i32(&self) -> i32 {
        self.child_lifecycle.pid()
    }

    pub(crate) fn shell_integration_token(&self) -> Option<&str> {
        self.shell_integration_token.as_deref()
    }

    /// Raw master-side fd, or -1 if already closed. Borrowed for the lifetime of
    /// the PTY; used only for `tcgetpgrp`-style foreground-process probing.
    pub fn master_fd_raw(&self) -> i32 {
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            return session.inspect_fd(|fd| fd).unwrap_or(-1);
        }
        self.master
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|fd| fd.as_raw_fd()))
            .unwrap_or(-1)
    }

    /// Presentation only. The caller must still enforce every execution guard.
    pub(crate) fn agent_execution_limitation(
        &self,
        integration_verified: bool,
    ) -> Option<crate::agent_capability::AgentExecutionLimitation> {
        crate::agent_capability::execution_limitation(
            self.agent_launch_limitation,
            self.shell_is_foreground().is_some(),
            integration_verified,
        )
    }

    /// Whether the PTY child/shell owns the foreground process group. `None`
    /// means the comparison is unavailable (notably Flatpak host bridging).
    pub(crate) fn shell_is_foreground(&self) -> Option<bool> {
        #[cfg(test)]
        if self.test_slave.is_some() {
            return self.test_foreground;
        }
        let foreground = self.foreground_group()?;
        let shell_group = unsafe { libc::getpgid(self.child_lifecycle.pid()) };
        (shell_group > 0).then_some(foreground == shell_group)
    }

    /// The PTY's foreground process group, whoever it is. `None` when the
    /// probe is unavailable (Flatpak host bridging, a closed master).
    pub(crate) fn foreground_group(&self) -> Option<i32> {
        #[cfg(test)]
        if self.test_slave.is_some() {
            let group = self.test_foreground_group.load(Ordering::Relaxed);
            return (group > 0).then_some(group);
        }
        if !self.foreground_identity_available {
            return None;
        }
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            let group = session.inspect_fd(|fd| unsafe { libc::tcgetpgrp(fd) })?;
            return (group > 0).then_some(group);
        }
        let fd = self.master_fd_raw();
        if fd < 0 {
            return None;
        }
        let foreground = unsafe { libc::tcgetpgrp(fd) };
        (foreground > 0).then_some(foreground)
    }

    #[cfg(test)]
    pub(crate) fn set_test_foreground_group(&self, group: Option<i32>) {
        self.test_foreground_group
            .store(group.unwrap_or(0), Ordering::Relaxed);
    }

    /// Keep the outgoing paste boundary in sync with parser-observed resets.
    /// The reader thread normally owns this bit; RIS is a semantic reset that
    /// must clear it before any later paste is encoded.
    pub(crate) fn set_shell_bracketed_paste(&self, enabled: bool) {
        self.shell_bracketed_paste.store(enabled, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn shell_bracketed_paste(&self) -> bool {
        self.shell_bracketed_paste.load(Ordering::Relaxed)
    }

    /// Filter one outgoing chunk and queue it.
    ///
    /// Every queued write to the shell goes through here, which covers this
    /// repo's ad-hoc writers — the history palette's raw command bytes, the
    /// queued startup command formatted with a bare trailing CR — that never see
    /// [`pty_input::encode_paste`].
    pub(crate) fn try_write_bytes(&self, data: &[u8]) -> Result<(), FdWriterSendError> {
        // A delayed clipboard completion can still hold an Rc<OwnedPty> after
        // its pane closed. kill() revokes input before closing the master; the
        // writer's duplicate descriptor must not grant that completion authority.
        if self.reader_cancelled.load(Ordering::Acquire) {
            return Err(FdWriterSendError {
                len: data.len(),
                reason: "PTY is closed",
            });
        }
        let modes = pty_input::PasteModes {
            // The guard does not track DECSET 2004; the reader thread below does.
            bracketed: self.shell_bracketed_paste.load(Ordering::Relaxed),
        };
        // Hold the guard through queue admission so the filtered bytes and the
        // frame state they produced commit as one step, in write order.
        let mut guard = match self.input_guard.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                // A poisoned guard means another thread panicked mid-filter. Its
                // frame state is unknowable, so start a fresh guard rather than
                // writing unfiltered bytes to a shell.
                let mut guard = poisoned.into_inner();
                *guard = pty_input::InputGuard::new();
                guard
            }
        };
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            return filter_and_queue_input(
                &mut guard,
                data,
                modes,
                |_, _| (),
                |bytes| {
                    let len = bytes.len();
                    session
                        .write_input(bytes)
                        .map_err(|error| shared_write_error(error, len))
                },
            );
        }
        let writer = self.input_tx.as_ref().ok_or(FdWriterSendError {
            len: data.len(),
            reason: "PTY writer is closed",
        })?;
        filter_and_admit_input(&mut guard, writer, data, modes)
    }

    #[cfg(anvil_shared_terminal)]
    pub(crate) fn write_protocol_reply(&self, data: &[u8]) -> Result<(), FdWriterSendError> {
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.shared_session {
            return session
                .write_reply(data)
                .map_err(|error| shared_write_error(error, data.len()));
        }
        self.try_write_bytes(data)
    }

    /// Observe accepted transport input for a future native display-origin
    /// fence. `None` means closed, busy, framed input or exhausted observation
    /// space. This neither grants submission authority nor acknowledges that
    /// the shell consumed any bytes; IME/preedit, geometry and lifecycle still
    /// require their own invalidation. No payload or private text is exposed.
    pub(crate) fn display_idle_input_stamp(&self) -> Option<u64> {
        if self.reader_cancelled.load(Ordering::Acquire) {
            return None;
        }
        let guard = self.input_guard.try_lock().ok()?;
        if guard.in_frame() {
            return None;
        }
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            return session.input_stamp();
        }
        self.input_tx.as_ref()?.display_idle_input_stamp()
    }

    /// Fail-closed, immediate dispatch for Chat's optional Send/Stop only.
    /// Ordinary typing/paste keeps its existing filtered FIFO path unchanged.
    /// Guard callbacks must be pure UI identity reads, never nested PTY calls.
    pub(crate) fn try_dispatch_chat_byte(
        &self,
        byte: u8,
        foreground: i32,
        require_shell: bool,
        target_is_current: impl FnOnce() -> bool,
    ) -> Result<(), FdWriterSendError> {
        let refused = |reason| FdWriterSendError { len: 1, reason };
        if !matches!(byte, b'\r' | 3) || foreground <= 0 {
            return Err(refused("unsupported optional action"));
        }
        let guard = self
            .input_guard
            .try_lock()
            .map_err(|_| refused("PTY input filter is busy"))?;
        if guard.in_frame() {
            return Err(refused("PTY paste frame is still open"));
        }
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            return if self.foreground_identity_available
                && session.try_write_control(byte, |actual| {
                    actual == foreground
                        && (!require_shell
                            || unsafe { libc::getpgid(self.child_lifecycle.pid()) } == actual)
                        && target_is_current()
                }) {
                Ok(())
            } else {
                Err(refused(
                    "PTY writer or optional action target is unavailable",
                ))
            };
        }
        // These two plain bytes cannot open a paste frame and do not mutate
        // InputGuard. Holding it prevents ordinary input from opening one
        // between this check and the single-byte syscall.
        let master = self
            .master
            .try_lock()
            .map_err(|_| refused("PTY descriptor is busy"))?;
        let fd = master
            .as_ref()
            .ok_or_else(|| refused("PTY is closed"))?
            .as_raw_fd();
        let writer = self
            .input_tx
            .as_ref()
            .ok_or_else(|| refused("PTY writer is closed"))?;
        writer.try_dispatch_byte(fd, byte, || {
            if self.reader_cancelled.load(Ordering::Acquire) || !target_is_current() {
                return false;
            }
            #[cfg(test)]
            if self.test_slave.is_some() {
                return self.test_foreground_group.load(Ordering::Relaxed) == foreground
                    && (!require_shell || self.test_foreground == Some(true));
            }
            if !self.foreground_identity_available {
                return false;
            }
            // Probe the actual locked descriptor immediately before write(1),
            // not a snapshot taken before async queue admission.
            let actual = unsafe { libc::tcgetpgrp(fd) };
            actual == foreground
                && (!require_shell
                    || unsafe { libc::getpgid(self.child_lifecycle.pid()) } == actual)
        })
    }

    pub fn write_bytes(&self, data: &[u8]) {
        if let Err(err) = self.try_write_bytes(data) {
            log::warn!("PTY input queue rejected {} byte(s): {err}", err.len());
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.try_resize(cols, rows);
    }

    pub(crate) fn try_resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.try_resize_with_pixels(cols, rows, (0, 0))
    }

    pub(crate) fn try_resize_with_pixels(
        &self,
        cols: u16,
        rows: u16,
        pixels: (u16, u16),
    ) -> io::Result<()> {
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            return session.resize_with_pixels(cols, rows, pixels);
        }
        let guard = self
            .master
            .lock()
            .map_err(|_| io::Error::other("PTY descriptor lock poisoned"))?;
        let fd = guard
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: pixels.0,
            ws_ypixel: pixels.1,
        };
        if unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &ws) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn lifecycle(&self) -> Arc<ChildLifecycle> {
        Arc::clone(&self.child_lifecycle)
    }

    pub(crate) fn withdrawal_work_probe(&self) -> Box<dyn Fn() -> bool> {
        let child = self.child_lifecycle.clone();
        let work = self.guard.withdrawal_work_probe();
        Box::new(move || child.exit_code().is_none() && work())
    }

    pub(crate) fn close_blocker(&self, empty_prompt: bool) -> Option<String> {
        if self.child_lifecycle.exit_code().is_some() {
            None
        } else {
            self.guard.blocker(empty_prompt, None)
        }
    }

    pub fn kill(&self) {
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            session.stop();
            return;
        }
        if let Some(writer) = &self.input_tx {
            writer.cancel();
        }
        request_reader_cancel(
            &self.reader_cancelled,
            self.reader_cancel_eventfd.as_deref(),
        );
        self.close_master_fd();
        self.child_lifecycle
            .terminate(EscalationPolicy::SESSION_DRAIN);
    }

    #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
    pub(crate) fn start_ordered_reader<F>(
        &self,
        output: impl FnMut(Vec<u8>, Option<std::time::Instant>) -> F + 'static,
        on_exit: impl FnOnce(PtyExit) + 'static,
    ) -> io::Result<glib::JoinHandle<()>>
    where
        F: std::future::Future<Output = ()> + 'static,
    {
        self.shared_session
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?
            .attach_ordered(output, on_exit)
    }

    pub(crate) fn start_stamped_reader(
        &self,
        mut callback: impl FnMut(Vec<u8>, Option<std::time::Instant>) + 'static,
        on_exit: impl FnOnce(PtyExit) + 'static,
    ) -> io::Result<()> {
        #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
        if let Some(session) = &self.shared_session {
            return session.attach(callback, on_exit);
        }
        self.start_reader(
            move |bytes| callback(bytes, Some(std::time::Instant::now())),
            on_exit,
        )
    }

    /// Spawn a background reader thread; deliver bounded data through a
    /// backpressured channel paced on the GLib main thread.
    pub fn start_reader<F, E>(&self, callback: F, on_exit: E) -> io::Result<()>
    where
        F: FnMut(Vec<u8>) + 'static,
        E: FnOnce(PtyExit) + 'static,
    {
        let reader_fd = match self
            .master
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().and_then(|fd| fd.try_clone().ok()))
        {
            Some(fd) => fd,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "PTY reader descriptor is unavailable",
                ))
            }
        };

        let child_lifecycle = Arc::clone(&self.child_lifecycle);
        let reader_cancelled = Arc::clone(&self.reader_cancelled);
        let (tx, rx) = mpsc::sync_channel::<PtyMsg>(PTY_QUEUE_CAPACITY);

        self.start_reader_timed(
            reader_fd,
            child_lifecycle,
            reader_cancelled,
            tx,
            rx,
            callback,
            on_exit,
        )
    }

    // The transport endpoints and the two one-shot callbacks have independent
    // ownership/lifetimes; a wrapper struct would add indirection without
    // reducing the unsafe FD boundary this helper centralizes.
    #[allow(clippy::too_many_arguments)]
    fn start_reader_timed<F, E>(
        &self,
        reader_fd: OwnedFd,
        child_lifecycle: Arc<ChildLifecycle>,
        reader_cancelled: Arc<AtomicBool>,
        tx: mpsc::SyncSender<PtyMsg>,
        rx: mpsc::Receiver<PtyMsg>,
        callback: F,
        on_exit: E,
    ) -> io::Result<()>
    where
        F: FnMut(Vec<u8>) + 'static,
        E: FnOnce(PtyExit) + 'static,
    {
        let reader_cancel_eventfd = self.reader_cancel_eventfd.as_ref().map(Arc::clone);
        let guard = Arc::clone(&self.guard);
        #[cfg(target_os = "linux")]
        let eventfd = {
            // SAFETY: eventfd returns a fresh descriptor on success; ownership
            // transfers immediately to `OwnedFd`.
            let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            (raw >= 0).then(|| Arc::new(unsafe { OwnedFd::from_raw_fd(raw) }))
        };
        #[cfg(target_os = "linux")]
        let wake_pending = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        let eventfd_for_thread = eventfd.as_ref().map(Arc::clone);
        #[cfg(target_os = "linux")]
        let wake_pending_for_thread = Arc::clone(&wake_pending);
        let reader = std::thread::Builder::new()
            .name("anvil-pty-reader".to_string())
            .spawn(move || {
                let mut reader_cancel_eventfd = reader_cancel_eventfd;
                let notify = || {
                    #[cfg(target_os = "linux")]
                    if let Some(eventfd) = eventfd_for_thread.as_deref() {
                        notify_eventfd_once(eventfd, &wake_pending_for_thread);
                    }
                };
                // The reader owns a duplicated descriptor. It can never observe a
                // different file after the model closes and the kernel reuses the
                // original descriptor number.
                let mut file = std::fs::File::from(reader_fd);
                let fd = file.as_raw_fd();
                let mut buf = [0u8; PTY_READ_CHUNK_BYTES];
                let mut tail = ExitTail::Complete;
                loop {
                    if reader_cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    if guard.ready_to_reap(&child_lifecycle) {
                        tail = jterm_core::pty_reader::drain_ready_exit_tail(
                            file.as_fd(),
                            |data| {
                                let sent = tx.send(PtyMsg::Data(data)).is_ok();
                                if sent {
                                    notify();
                                }
                                sent
                            },
                            || reader_cancelled.load(Ordering::Acquire),
                        ).unwrap_or_default();
                        break;
                    }
                    match poll_pty_or_reader_cancel(
                        fd,
                        reader_cancel_eventfd.as_ref().map(|eventfd| eventfd.as_raw_fd()),
                    ) {
                        Ok(ReaderPoll::PtyReady) => {}
                        Ok(ReaderPoll::Cancelled) => break,
                        Ok(ReaderPoll::TimedOut) => continue,
                        Ok(ReaderPoll::CancelUnavailable(error)) => {
                            log::warn!(
                                "PTY reader cancel eventfd unavailable; reverting to {} ms polling: {error}",
                                READER_CANCEL_FALLBACK_POLL_MS
                            );
                            reader_cancel_eventfd = None;
                            continue;
                        }
                        Err(error) => {
                            log::warn!("PTY reader poll stopped: {error}");
                            break;
                        }
                    }
                    match file.read(&mut buf) {
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                            ) =>
                        {
                            continue;
                        }
                        Ok(0) | Err(_) => {
                            break;
                        }
                        Ok(n) => {
                            let mut combined = Vec::with_capacity(PTY_READ_CHUNK_BYTES);
                            combined.extend_from_slice(&buf[..n]);
                            coalesce_pending(fd, &mut file, &mut buf, &mut combined);
                            if tx.send(PtyMsg::Data(combined)).is_err() {
                                break;
                            }
                            notify();
                        }
                    }
                }
                if reader_cancelled.load(Ordering::Acquire) {
                    // Dropping the sole producer disconnects the GLib receiver,
                    // which removes its source and releases all captured
                    // widgets/OwnedPty handles even if a descendant keeps the
                    // slave side open.
                    drop(tx);
                    notify();
                    return;
                }
                reap_child(&child_lifecycle, &guard, &tx, tail);
                notify();
            });
        if let Err(error) = reader {
            self.close_master_fd();
            self.child_lifecycle.force_kill_and_reap();
            return Err(error);
        }

        #[cfg(target_os = "linux")]
        if let Some(eventfd) = eventfd {
            #[cfg(anvil_shared_terminal)]
            {
                let mut dispatch = jterm_gtk_view::PtyDispatch::new(rx, callback, on_exit);
                unix_fd_add_local(eventfd.as_raw_fd(), move || {
                    dispatch.on_wake(
                        &wake_pending,
                        || {
                            let _ = drain_eventfd(eventfd.as_raw_fd());
                        },
                        || rearm_dispatch(&eventfd, &wake_pending),
                    )
                });
            }
            #[cfg(not(anvil_shared_terminal))]
            {
                let mut callback = callback;
                let on_exit = std::cell::Cell::new(Some(on_exit));

                unix_fd_add_local(eventfd.as_raw_fd(), move || {
                    let _ = drain_eventfd(eventfd.as_raw_fd());

                    // A producer may enqueue between the first empty read and
                    // clearing `wake_pending`. Recheck after clearing so that
                    // transition cannot lose its only eventfd notification.
                    let message = match rx.try_recv() {
                        Ok(message) => message,
                        Err(mpsc::TryRecvError::Empty) => {
                            wake_pending.store(false, Ordering::Release);
                            match rx.try_recv() {
                                Ok(message) => {
                                    wake_pending.store(true, Ordering::Release);
                                    let _ = drain_eventfd(eventfd.as_raw_fd());
                                    message
                                }
                                Err(mpsc::TryRecvError::Empty) => return true,
                                Err(mpsc::TryRecvError::Disconnected) => return false,
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => return false,
                    };

                    match message {
                        PtyMsg::Data(data) => {
                            callback(data);
                            // Re-arm at idle priority rather than after a fixed
                            // sleep. This watch is itself a DEFAULT_IDLE source, so
                            // GTK's input handling (DEFAULT) and its frame clock
                            // (HIGH_IDLE + 20) both preempt the loop: the frame
                            // boundary comes from the priority that is already
                            // there instead of from a constant that has to guess
                            // one. The former fixed 8 ms re-arm handed the renderer
                            // at most one 32 KiB chunk per tick — a ~4 MiB/s
                            // ceiling that spent ~98% of each interval asleep, and
                            // it showed: measured over `seq 1 200000` in a 1600x1000
                            // pane, the screen only reached a new frame every 6th
                            // capture frame (~200 ms of visibly frozen output at a
                            // time), and the run took 2478 ms from Enter to the
                            // last repaint. Idle re-arm: no gap above one capture
                            // frame, 1830 ms end to end. Responsiveness under a
                            // 20 MiB stream is unchanged — Ctrl+Shift+P still
                            // raised the palette within 200 ms in both — and peak
                            // RSS over a 40 MiB runaway grew by 15 MiB, bounded by
                            // the same output ring and scrollback caps as before.
                            rearm_dispatch(&eventfd, &wake_pending);
                            true
                        }
                        PtyMsg::Exit(code) => {
                            if let Some(f) = on_exit.take() {
                                f(code);
                            }
                            false
                        }
                    }
                });
            }
            return Ok(());
        }

        // eventfd is Linux-specific and can also fail under descriptor
        // pressure. Retain the original timer transport as a safe fallback.
        #[cfg(anvil_shared_terminal)]
        {
            let mut dispatch = jterm_gtk_view::PtyDispatch::new(rx, callback, on_exit);
            glib::timeout_add_local_full(
                PTY_DISPATCH_INTERVAL,
                glib::Priority::DEFAULT_IDLE,
                move || {
                    if dispatch.on_poll() {
                        glib::ControlFlow::Continue
                    } else {
                        glib::ControlFlow::Break
                    }
                },
            );
        }
        #[cfg(not(anvil_shared_terminal))]
        {
            let mut callback = callback;
            let on_exit = std::cell::Cell::new(Some(on_exit));
            let rx = std::cell::RefCell::new(rx);

            glib::timeout_add_local_full(
                PTY_DISPATCH_INTERVAL,
                glib::Priority::DEFAULT_IDLE,
                move || {
                    let mut processed = 0usize;
                    loop {
                        match rx.borrow().try_recv() {
                            Ok(PtyMsg::Data(data)) => {
                                callback(data);
                                processed += 1;
                                if processed >= MAX_MESSAGES_PER_DISPATCH {
                                    return glib::ControlFlow::Continue;
                                }
                            }
                            Ok(PtyMsg::Exit(code)) => {
                                if let Some(f) = on_exit.take() {
                                    f(code);
                                }
                                return glib::ControlFlow::Break;
                            }
                            Err(mpsc::TryRecvError::Empty) => {
                                return glib::ControlFlow::Continue;
                            }
                            Err(mpsc::TryRecvError::Disconnected) => {
                                return glib::ControlFlow::Break;
                            }
                        }
                    }
                },
            );
        }
        Ok(())
    }
}

fn reap_child(
    child_lifecycle: &Arc<ChildLifecycle>,
    guard: &crate::gtk_process::Guard,
    tx: &mpsc::SyncSender<PtyMsg>,
    tail: ExitTail,
) {
    let started = std::time::Instant::now();
    let mut termination_requested = false;
    loop {
        if let Some(code) = guard.poll_reap(child_lifecycle) {
            let _ = tx.send(PtyMsg::Exit(PtyExit { code, tail }));
            return;
        }
        // EOF normally precedes shell exit by only a few milliseconds. If an
        // unusual detached child keeps the pid alive, terminate it instead of
        // leaving the reader source and its captured widget tree resident.
        if !termination_requested && started.elapsed() >= std::time::Duration::from_secs(5) {
            log::warn!(
                "PTY reader reached EOF but child {} is still alive; terminating it",
                child_lifecycle.pid()
            );
            child_lifecycle.terminate(EscalationPolicy::SESSION_DRAIN);
            termination_requested = true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Briefly poll the PTY master for more bytes already on the wire and append
/// them onto `combined`.
///
/// The bound that matters is `PTY_READ_CHUNK_BYTES` — one delivered chunk, one
/// main-thread callback — plus a small wall-clock budget so a firehose cannot
/// park the reader here. It used to be a count of follow-up reads instead, and
/// that count, not the byte cap, is what every chunk actually hit: a line-
/// buffered writer such as `seq` emits one small write per line, so nine reads
/// delivered ~700 bytes and the 32 KiB the comment promised was never reached.
/// Every per-chunk fixed cost in the pipeline — the GLib idle round trip and
/// the source churn it causes, the chunk `Vec`, the parse pass, the activity
/// fan-out, the `vte_terminal_feed` call — was therefore paid about twelve
/// times more often than the design intended.
///
/// Every poll still waits a millisecond, exactly as before — that is what
/// merges the writes of a producer the reader can outrun, which is most of
/// them: a paced writer leaves the tty buffer momentarily empty between writes,
/// and a zero-timeout follow-up poll would stop coalescing at the first such
/// gap and deliver SMALLER chunks than the old loop did. The budget, not the
/// poll timeout, is what bounds the dwell, and at 2 ms it is a quarter of the
/// 8 ms the old nine-poll loop could spend.
fn coalesce_pending(fd: RawFd, file: &mut std::fs::File, buf: &mut [u8], combined: &mut Vec<u8>) {
    let started = std::time::Instant::now();
    while combined.len() < PTY_READ_CHUNK_BYTES && started.elapsed() < PTY_COALESCE_BUDGET {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut pfd as *mut _, 1, 1) };
        if r <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            break;
        }
        let remaining = PTY_READ_CHUNK_BYTES - combined.len();
        let read_len = remaining.min(buf.len());
        match file.read(&mut buf[..read_len]) {
            Ok(0) | Err(_) => break,
            Ok(m) => combined.extend_from_slice(&buf[..m]),
        }
    }
}

/// Ask the dispatch watch to look at the queue again once GTK has run
/// everything more urgent.
///
/// Signalling the eventfd from inside its own callback is enough: the watch is
/// level-triggered on readability, so GLib sees it ready on the very next poll,
/// and because the watch sits at `DEFAULT_IDLE` the main loop still dispatches
/// every ready input event (`DEFAULT`) and frame-clock tick (`HIGH_IDLE + 20`)
/// ahead of it — GLib only dispatches the highest-priority band that is ready.
/// This used to hop through a throwaway `idle_add_local_once` at the same
/// priority, which bought nothing the priority does not already guarantee and
/// cost one GSource create + dispatch + destroy and one extra main-loop
/// iteration per delivered chunk. With ~2000 chunks in a 1.3 MB stream, that
/// churn was the largest userspace cost left after the paint fixes
/// (`g_source_ref` / `g_source_iter_next` / `g_source_unref_internal`).
///
/// `wake_pending` stays set, so the reader thread does not also signal and
/// the eventfd counter cannot run away. If the signal fails the flag is
/// cleared, which hands the next wakeup back to the reader thread rather than
/// leaving the queue armed with nobody scheduled to drain it.
#[cfg(target_os = "linux")]
fn rearm_dispatch(eventfd: &Arc<OwnedFd>, wake_pending: &Arc<AtomicBool>) {
    if signal_eventfd(eventfd.as_raw_fd()).is_err() {
        wake_pending.store(false, Ordering::Release);
    }
}

fn notify_eventfd_once(eventfd: &OwnedFd, wake_pending: &AtomicBool) {
    if !wake_pending.swap(true, Ordering::AcqRel) && signal_eventfd(eventfd.as_raw_fd()).is_err() {
        // Do not leave the queue permanently armed without a kernel wakeup.
        // EINTR is retried below; this covers any other write failure.
        wake_pending.store(false, Ordering::Release);
    }
}

#[cfg(target_os = "linux")]
fn drain_eventfd(eventfd: RawFd) -> io::Result<()> {
    let mut value = 0u64;
    loop {
        // SAFETY: eventfd reads exactly one native u64. The descriptor is
        // nonblocking, so a raced or redundant drain is harmless.
        let read = unsafe {
            libc::read(
                eventfd,
                (&mut value as *mut u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            )
        };
        if read == std::mem::size_of::<u64>() as isize {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() == io::ErrorKind::WouldBlock {
            return Ok(());
        }
        return Err(error);
    }
}

#[cfg(target_os = "linux")]
fn signal_eventfd(eventfd: RawFd) -> io::Result<()> {
    let value = 1u64;
    loop {
        // SAFETY: eventfd writes exactly one native u64. EAGAIN is harmless:
        // it means a kernel wakeup is already pending in the counter.
        let written = unsafe {
            libc::write(
                eventfd,
                (&value as *const u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            )
        };
        if written == std::mem::size_of::<u64>() as isize {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() == io::ErrorKind::WouldBlock {
            return Ok(());
        }
        return Err(error);
    }
}

/// Bare, display-independent PTY plumbing for reader-dispatch tests.
#[cfg(test)]
impl OwnedPty {
    pub(crate) fn from_openpty(foreground: Option<bool>) -> io::Result<Self> {
        Self::from_openpty_inner(foreground, false)
    }

    /// A nonexecuting session leader for asynchronous native display fixtures.
    /// The production reader must see a live child until the fixture closes;
    /// otherwise its exit guard correctly retires the parser before GTK maps.
    /// Existing kill/Drop ownership terminates and reaps this idle child.
    pub(crate) fn from_live_openpty(foreground: Option<bool>) -> io::Result<Self> {
        Self::from_openpty_inner(foreground, true)
    }

    fn from_openpty_inner(foreground: Option<bool>, keep_child_alive: bool) -> io::Result<Self> {
        let OpenptyResult { master, slave } = openpty_cloexec(None)?;
        prepare_test_slave(&slave);
        // SAFETY: the child uses only async-signal-safe syscalls after fork.
        let (exec_read, exec_write) = crate::gtk_process::exec_barrier()?;
        let child_fds = [
            master.as_raw_fd(),
            slave.as_raw_fd(),
            exec_read.as_raw_fd(),
            exec_write.as_raw_fd(),
        ];
        #[cfg(target_os = "linux")]
        let parent_pid = unsafe { libc::getpid() };
        let child = match unsafe { unistd::fork() }.map_err(io::Error::other)? {
            ForkResult::Child => unsafe {
                libc::setsid();
                if keep_child_alive {
                    // A panicking test process may exit before its normal
                    // owner drops. Do not leave the inert fixture behind.
                    #[cfg(target_os = "linux")]
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                        || libc::getppid() != parent_pid
                    {
                        libc::_exit(1);
                    }
                    // No terminal endpoints are owned by this placeholder.
                    // Closing the barrier after setsid publishes its session
                    // identity without exec or a Rust destructor after fork.
                    for fd in child_fds {
                        libc::close(fd);
                    }
                    loop {
                        libc::pause();
                    }
                }
                libc::_exit(0);
            },
            ForkResult::Parent { child } => child,
        };
        if let Err(error) = crate::gtk_process::wait_exec_barrier(exec_read, exec_write) {
            kill_and_reap_unreferenced_child(child);
            return Err(error);
        }
        let child_lifecycle = match ChildLifecycle::new(child.as_raw(), ReapOwner::Ours) {
            Ok(lifecycle) => lifecycle,
            Err(error) => {
                kill_and_reap_unreferenced_child(child);
                return Err(error);
            }
        };
        let writer_fd = match master.try_clone() {
            Ok(fd) => fd,
            Err(error) => {
                child_lifecycle.force_kill_and_reap();
                return Err(error);
            }
        };
        let input_tx = match spawn_cancellable_fd_writer(writer_fd, "anvil-test-pty-writer") {
            Ok(tx) => tx,
            Err(error) => {
                child_lifecycle.force_kill_and_reap();
                return Err(error);
            }
        };
        Ok(Self {
            #[cfg(all(anvil_shared_terminal, target_os = "linux"))]
            shared_session: None,
            master: Arc::new(Mutex::new(Some(master))),
            input_tx: Some(input_tx),
            guard: crate::gtk_process::Guard::capture(child.as_raw(), None),
            child_lifecycle,
            foreground_identity_available: true,
            agent_launch_limitation: None,
            reader_cancelled: Arc::new(AtomicBool::new(false)),
            reader_cancel_eventfd: create_reader_cancel_eventfd(),
            input_guard: Mutex::new(pty_input::InputGuard::new()),
            shell_bracketed_paste: Arc::new(AtomicBool::new(false)),
            shell_integration_token: None,
            test_slave: Some(slave),
            test_foreground: foreground,
            test_foreground_group: std::sync::atomic::AtomicI32::new(0),
        })
    }

    /// Observe the real kernel PTY size, rather than repeating the UI's size
    /// formula in a geometry test. This helper exists only in test builds.
    fn test_writer(&self) -> &FdWriter {
        self.input_tx.as_ref().expect("legacy test PTY writer")
    }

    pub(crate) fn test_slave_winsize(&self) -> (u16, u16) {
        let slave = self.test_slave.as_ref().expect("test PTY slave");
        let mut size = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the slave fd is live and size is writable for TIOCGWINSZ.
        assert_eq!(
            unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCGWINSZ, &mut size) },
            0
        );
        (size.ws_col, size.ws_row)
    }

    /// Drive the production PTY reader and parser with bounded fixture output.
    pub(crate) fn emit_test_output(&self, bytes: &[u8]) {
        assert!(bytes.len() <= 4096, "bounded fixture output");
        let slave = self.test_slave.as_ref().expect("test PTY slave");
        write_all_fd(slave.as_raw_fd(), bytes).expect("write fixture output");
    }

    /// Reproduce the reviewer's empty-queue/blocked-in-flight transport window.
    pub(crate) fn test_start_inflight_input(&self) -> usize {
        self.try_write_bytes(&vec![b'x'; FD_WRITER_MAX_MESSAGE_BYTES])
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let queue = self.test_writer().shared.queue.lock().unwrap();
            if queue.in_flight && queue.messages.is_empty() {
                break;
            }
            drop(queue);
            assert!(
                std::time::Instant::now() < deadline,
                "writer did not dequeue"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        FD_WRITER_MAX_MESSAGE_BYTES
    }

    /// Read a complete expected FIFO prefix, including gaps between kernel
    /// chunks; the short drain helper intentionally stops after one burst.
    pub(crate) fn drain_test_slave_exact(&self, expected: usize) -> Vec<u8> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut bytes = Vec::new();
        while bytes.len() < expected {
            assert!(
                std::time::Instant::now() < deadline,
                "PTY FIFO drain timed out: {}/{}",
                bytes.len(),
                expected
            );
            bytes.extend(self.drain_test_slave(std::time::Duration::from_millis(10)));
        }
        assert_eq!(bytes.len(), expected, "unexpected optional-action bytes");
        bytes
    }

    pub(crate) fn drain_test_slave(&self, wait: std::time::Duration) -> Vec<u8> {
        let Some(slave) = self.test_slave.as_ref() else {
            return Vec::new();
        };
        let fd = slave.as_raw_fd();
        let deadline = std::time::Instant::now() + wait;
        let mut drained = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            // SAFETY: `buffer` is writable and `fd` is owned by this object.
            let read = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if read > 0 {
                drained.extend_from_slice(&buffer[..read as usize]);
                continue;
            }
            if read == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == io::ErrorKind::WouldBlock
                && drained.is_empty()
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            break;
        }
        drained
    }
}

#[cfg(test)]
fn prepare_test_slave(slave: &OwnedFd) {
    let fd = slave.as_raw_fd();
    // SAFETY: `fd` and the local termios value are valid for these syscalls.
    unsafe {
        let mut attrs: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut attrs) == 0 {
            libc::cfmakeraw(&mut attrs);
            let _ = libc::tcsetattr(fd, libc::TCSANOW, &attrs);
        }
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

impl jterm_gtk_view::Pty for OwnedPty {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        self.try_write_bytes(bytes)
            .map_err(|error| error.to_string())
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.try_resize(cols, rows)
            .map_err(|error| error.to_string())
    }

    fn resize_with_pixels(
        &self,
        cols: u16,
        rows: u16,
        pixels: Option<(u16, u16)>,
    ) -> Result<(), String> {
        self.try_resize_with_pixels(cols, rows, pixels.unwrap_or_default())
            .map_err(|error| error.to_string())
    }

    fn stop(&self) {
        self.kill();
    }

    fn start_reader(
        &self,
        output: impl FnMut(Vec<u8>) + 'static,
        exited: impl FnOnce(jterm_core::exit_status::PtyExit) + 'static,
    ) -> Result<(), String> {
        OwnedPty::start_reader(self, output, exited).map_err(|error| error.to_string())
    }
}

impl Drop for OwnedPty {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_display_recorder_uses_owned_child_teardown() {
        use std::time::{Duration, Instant};

        let pty = OwnedPty::from_live_openpty(Some(true)).unwrap();
        let child = pty.lifecycle();
        assert!(child.exit_code().is_none());
        assert!(!pty.guard.ready_to_reap(&child));
        drop(pty);
        let deadline = Instant::now() + Duration::from_secs(3);
        while child.exit_code().is_none() {
            assert!(
                Instant::now() < deadline,
                "the fixture child must be reaped"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn guarded_chat_dispatch_refuses_inflight_without_delaying_actions_and_keeps_fifo() {
        let pty = OwnedPty::from_openpty(Some(true)).unwrap();
        pty.set_test_foreground_group(Some(101));
        let earlier = pty.test_start_inflight_input();
        {
            let queue = pty.test_writer().shared.queue.lock().unwrap();
            assert!(queue.in_flight && queue.messages.is_empty() && queue.bytes == 0);
        }
        for byte in [3, b'\r'] {
            assert!(pty
                .try_dispatch_chat_byte(byte, 101, false, || true)
                .is_err());
        }
        // The exact old-probe barrier: old actions must not have entered the
        // raw queue even though its full capacity is now available.
        std::thread::sleep(Duration::from_millis(100));
        assert!(pty
            .test_writer()
            .shared
            .queue
            .lock()
            .unwrap()
            .messages
            .is_empty());
        pty.set_test_foreground_group(Some(202));
        pty.try_write_bytes(b"ordinary FIFO tail").unwrap();
        let bytes = pty.drain_test_slave_exact(earlier + b"ordinary FIFO tail".len());
        assert!(bytes[..earlier].iter().all(|byte| *byte == b'x'));
        assert_eq!(&bytes[earlier..], b"ordinary FIFO tail");
        let deadline = Instant::now() + Duration::from_secs(2);
        while pty.test_writer().shared.queue.lock().unwrap().in_flight {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        pty.try_dispatch_chat_byte(3, 202, false, || true).unwrap();
        pty.try_dispatch_chat_byte(b'\r', 202, true, || true)
            .unwrap();
        assert_eq!(pty.drain_test_slave(Duration::from_millis(20)), [3, b'\r']);
    }

    #[test]
    fn guarded_chat_dispatch_refuses_queue_and_lock_contention() {
        let pty = OwnedPty::from_openpty(Some(true)).unwrap();
        pty.set_test_foreground_group(Some(101));
        // Same real mutex that admission, dequeue and completion use.
        let queue = pty.test_writer().shared.queue.lock().unwrap();
        assert!(pty
            .try_dispatch_chat_byte(3, 101, false, || true)
            .unwrap_err()
            .to_string()
            .contains("busy"));
        drop(queue);
        let master = pty.master.lock().unwrap();
        assert!(pty.try_dispatch_chat_byte(3, 101, false, || true).is_err());
        drop(master);
        let filter = pty.input_guard.lock().unwrap();
        assert!(pty.try_dispatch_chat_byte(3, 101, false, || true).is_err());
        drop(filter);
        pty.test_start_inflight_input();
        pty.try_write_bytes(&vec![b'y'; FD_WRITER_MAX_MESSAGE_BYTES])
            .unwrap();
        assert!(!pty
            .test_writer()
            .shared
            .queue
            .lock()
            .unwrap()
            .messages
            .is_empty());
        assert!(pty.try_dispatch_chat_byte(3, 101, false, || true).is_err());
        pty.kill();
    }

    #[test]
    fn guarded_chat_dispatch_kernel_eagain_never_queues_or_retries() {
        let pty = OwnedPty::from_openpty(Some(true)).unwrap();
        pty.set_test_foreground_group(Some(101));
        let fd = pty.master_fd_raw();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut ordinary = 0;
        let mut accepted = 0;
        loop {
            assert!(Instant::now() < deadline, "kernel input did not saturate");
            // Test-only kernel filling while the production writer is idle.
            let bytes = [b'x'; 4096];
            loop {
                let count = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
                if count > 0 {
                    ordinary += count as usize;
                } else {
                    assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
                    break;
                }
            }
            // The line discipline may briefly make room between the fill and
            // write(1). Count any real success; the first refusal must be final.
            if pty.try_dispatch_chat_byte(3, 101, false, || true).is_err() {
                break;
            }
            accepted += 1;
        }
        {
            let queue = pty.test_writer().shared.queue.lock().unwrap();
            assert!(!queue.in_flight && queue.messages.is_empty());
        }
        pty.set_test_foreground_group(Some(202));
        std::thread::sleep(Duration::from_millis(100));
        let received = pty.drain_test_slave_exact(ordinary + accepted);
        assert_eq!(received.iter().filter(|byte| **byte == 3).count(), accepted);
        assert_eq!(
            received.iter().filter(|byte| **byte == b'x').count(),
            ordinary
        );
        assert!(pty.drain_test_slave(Duration::from_millis(30)).is_empty());
    }

    #[test]
    fn guarded_chat_dispatch_checks_real_shell_foreground_at_write() {
        ensure_inherited_environment_captured();
        let pty = OwnedPty::spawn(&["/bin/sh", "-i"], None, &[("PS1", "guarded-ready> ")])
            .expect("spawn real job-control shell");
        let ready = b"guarded-ready> ";
        let output = read_until(pty.master_fd_raw(), ready, Duration::from_secs(5));
        assert!(output.windows(ready.len()).any(|part| part == ready));
        let shell = pty.foreground_group().expect("shell foreground");
        assert_eq!(pty.shell_is_foreground(), Some(true));
        // A foreground-group change precedes exec. Require the new process
        // to consume a complete line and transform it before sending Ctrl+C.
        // Echo cannot produce the numbered line, and cat will keep reading
        // without relying on the timing of a shell trap around a builtin.
        pty.try_write_bytes(b"cat -n\r").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while pty.foreground_group().is_none_or(|group| group == shell) {
            assert!(Instant::now() < deadline, "cat never became foreground");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Submit a separate input event. Unframed multiline paste is
        // deliberately truncated by the production input guard.
        pty.try_write_bytes(b"guarded-child\r").unwrap();
        let marker = b"1\tguarded-child";
        let output = read_until(pty.master_fd_raw(), marker, Duration::from_secs(5));
        assert!(
            output.windows(marker.len()).any(|part| part == marker),
            "child did not acknowledge the input: {output:?}"
        );
        let child = pty.foreground_group().expect("child foreground");
        assert_ne!(child, shell);
        assert_eq!(pty.shell_is_foreground(), Some(false));
        // A captured ready-prompt token cannot send Enter to the new real
        // foreground job, even when its UI generation callback still agrees.
        assert!(pty
            .try_dispatch_chat_byte(b'\r', shell, true, || true)
            .is_err());
        assert!(pty
            .try_dispatch_chat_byte(3, shell, false, || true)
            .is_err());
        // Even matching foreground is insufficient for the Send shell guard.
        assert!(pty
            .try_dispatch_chat_byte(b'\r', child, true, || true)
            .is_err());
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if pty.try_dispatch_chat_byte(3, child, false, || true).is_ok() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "idle immediate interrupt was not accepted"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let output = read_until(pty.master_fd_raw(), ready, Duration::from_secs(5));
        assert!(
            output.windows(ready.len()).any(|part| part == ready),
            "prompt missing after Ctrl+C, foreground {:?}, output {output:?}",
            pty.foreground_group()
        );
        assert_eq!(pty.foreground_group(), Some(shell));
        assert!(pty
            .try_dispatch_chat_byte(3, child, false, || true)
            .is_err());
        pty.kill();
    }

    #[test]
    fn guarded_chat_dispatch_rechecks_identity_foreground_fd_frame_and_close() {
        let pty = OwnedPty::from_openpty(Some(true)).unwrap();
        pty.set_test_foreground_group(Some(101));
        assert!(pty.try_dispatch_chat_byte(3, 101, false, || false).is_err());
        // Change the ownership at the last guard, rather than at button paint.
        assert!(pty
            .try_dispatch_chat_byte(3, 101, false, || {
                pty.set_test_foreground_group(Some(202));
                true
            })
            .is_err());
        assert!(pty.drain_test_slave(Duration::from_millis(10)).is_empty());
        let fd = pty.master_fd_raw();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags & libc::O_NONBLOCK != 0);
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) },
            0
        );
        assert!(pty.try_dispatch_chat_byte(3, 202, false, || true).is_err());
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFL, flags) }, 0);
        *pty.input_guard.lock().unwrap() = input_guard_with_frame(true);
        assert!(pty.try_dispatch_chat_byte(3, 202, false, || true).is_err());
        *pty.input_guard.lock().unwrap() = input_guard_with_frame(false);
        assert!(pty
            .try_dispatch_chat_byte(b'X', 202, false, || true)
            .is_err());
        pty.kill();
        assert!(pty.try_dispatch_chat_byte(3, 202, false, || true).is_err());
        assert!(pty.drain_test_slave(Duration::from_millis(10)).is_empty());
    }

    #[test]
    fn optional_byte_syscall_is_once_and_only_exact_success_accepts() {
        for outcome in [
            Ok(0),
            Err(io::ErrorKind::WouldBlock),
            Err(io::ErrorKind::Interrupted),
            Ok(2),
        ] {
            let calls = std::cell::Cell::new(0);
            assert!(write_optional_byte_once(3, |bytes| {
                calls.set(calls.get() + 1);
                assert_eq!(bytes, [3]);
                outcome.map_err(io::Error::from)
            })
            .is_err());
            assert_eq!(calls.get(), 1);
        }
        assert!(write_optional_byte_once(3, |_| Ok(1)).is_ok());
    }

    #[test]
    fn killed_pane_rejects_late_clipboard_completion() {
        let target = super::OwnedPty::from_openpty(Some(true)).unwrap();
        target.kill();
        target.kill();
        assert!(target.try_write_bytes(b"late clipboard").is_err());
        assert!(target
            .drain_test_slave(std::time::Duration::from_millis(20))
            .is_empty());
    }

    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn cancellable_writer_keeps_partial_offsets_across_interruptions_and_backpressure() {
        let cancelled = AtomicBool::new(false);
        let mut steps = VecDeque::from([
            Err(io::ErrorKind::Interrupted),
            Ok(2),
            Err(io::ErrorKind::WouldBlock),
            Err(io::ErrorKind::Interrupted),
            Ok(4),
        ]);
        let mut supplied = Vec::new();
        let mut waits = 0;
        assert!(write_cancellable_with(
            b"abcdef",
            &cancelled,
            |bytes| {
                supplied.push(bytes.to_vec());
                steps.pop_front().unwrap().map_err(io::Error::from)
            },
            || {
                waits += 1;
                Err(io::Error::from(io::ErrorKind::Interrupted))
            },
        )
        .unwrap());
        assert_eq!(waits, 1);
        assert_eq!(
            supplied,
            [
                b"abcdef".to_vec(),
                b"abcdef".to_vec(),
                b"cdef".to_vec(),
                b"cdef".to_vec(),
                b"cdef".to_vec(),
            ]
        );
    }

    #[test]
    fn cancellable_writer_stops_before_write_during_wait_and_after_partial_write() {
        for stage in 0..3 {
            let cancelled = AtomicBool::new(stage == 0);
            let calls = std::cell::Cell::new(0);
            let completed = write_cancellable_with(
                b"abc",
                &cancelled,
                |_| {
                    calls.set(calls.get() + 1);
                    if stage == 1 {
                        Err(io::Error::from(io::ErrorKind::WouldBlock))
                    } else {
                        cancelled.store(true, Ordering::Release);
                        Ok(1)
                    }
                },
                || {
                    cancelled.store(true, Ordering::Release);
                    Ok(())
                },
            )
            .unwrap();
            assert!(!completed);
            assert_eq!(calls.get(), usize::from(stage != 0));
        }
    }

    #[test]
    fn cancellable_writer_preserves_real_errors_and_rejects_zero_writes() {
        let cancelled = AtomicBool::new(false);
        for code in [libc::EPIPE, libc::EIO] {
            let error = write_cancellable_with(
                b"x",
                &cancelled,
                |_| Err(io::Error::from_raw_os_error(code)),
                || panic!("terminal errors must not poll"),
            )
            .unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code));
        }
        let error = write_cancellable_with(b"x", &cancelled, |_| Ok(0), || Ok(())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
    }

    #[test]
    fn cancellation_request_blocks_admission_before_queue_close() {
        let writer = queued_writer(false, 0);
        // Model the gap after cancel's atomic store but before it acquires
        // the queue mutex: closed is still false, admission must fail.
        writer.shared.cancelled.store(true, Ordering::Release);
        assert!(writer.send(b"late".to_vec()).is_err());
        let queue = writer.shared.queue.lock().unwrap();
        assert!(!queue.closed);
        assert!(queue.messages.is_empty());
        assert_eq!(queue.bytes, 0);
    }

    #[test]
    fn last_sender_drop_cancels_idle_writer_but_earlier_clone_drop_does_not() {
        let pair = openpty_cloexec(None).unwrap();
        let writer = spawn_cancellable_fd_writer(pair.master, "anvil-drop-writer-test").unwrap();
        let last_sender = writer.clone();
        let shared = writer.shared.clone();
        drop(writer);
        assert!(!shared.cancelled.load(Ordering::Acquire));
        drop(last_sender);
        assert!(shared.cancelled.load(Ordering::Acquire));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !shared.finished.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "last sender did not retire writer"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(unsafe { libc::fcntl(pair.slave.as_raw_fd(), libc::F_GETFD) } >= 0);
    }

    #[test]
    fn cancelled_backpressured_writer_retires_while_slave_remains_open() {
        let pair = openpty_cloexec(None).unwrap();
        prepare_test_slave(&pair.slave);
        let observer = pair.master.try_clone().unwrap();
        let flags_before = unsafe { libc::fcntl(observer.as_raw_fd(), libc::F_GETFL) };
        let writer = spawn_cancellable_fd_writer(pair.master, "anvil-cancel-writer-test").unwrap();
        let flags_after = unsafe { libc::fcntl(observer.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(flags_after, flags_before | libc::O_NONBLOCK);
        let surviving_sender = writer.clone();
        writer
            .send(vec![b'x'; FD_WRITER_MAX_MESSAGE_BYTES])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut available: libc::c_int = 0;
            assert_eq!(
                unsafe { libc::ioctl(pair.slave.as_raw_fd(), libc::FIONREAD, &mut available) },
                0
            );
            if available > 0 {
                break;
            }
            assert!(Instant::now() < deadline, "writer made no progress");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!writer.shared.finished.load(Ordering::Acquire));
        writer.cancel();
        writer.cancel();
        assert!(surviving_sender.send(b"late".to_vec()).is_err());
        {
            let queue = writer.shared.queue.lock().unwrap();
            assert!(queue.messages.is_empty());
            assert_eq!(queue.bytes, 0);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !writer.shared.finished.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "writer did not retire");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Completion is recorded only after the worker drops its owned fd.
        // Both our slave and observer remain live throughout this assertion.
        assert!(unsafe { libc::fcntl(pair.slave.as_raw_fd(), libc::F_GETFD) } >= 0);
    }

    #[test]
    fn both_pty_ends_are_close_on_exec() {
        let pair = openpty_cloexec(None).unwrap();
        for fd in [&pair.master, &pair.slave] {
            // SAFETY: the pair keeps both descriptors live during this check.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            assert!(flags >= 0);
            assert_ne!(flags & libc::FD_CLOEXEC, 0);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn later_exec_does_not_inherit_another_panes_pty() {
        let pair = openpty_cloexec(None).unwrap();
        let master = move_fd_above_stdio(pair.master).unwrap();
        let slave = move_fd_above_stdio(pair.slave).unwrap();
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("test ! -e /proc/self/fd/$1 && test ! -e /proc/self/fd/$2")
            .arg("anvil-pty-inheritance-test")
            .arg(master.as_raw_fd().to_string())
            .arg(slave.as_raw_fd().to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Production used to run this raw scan before dispatching the same bytes
    /// through the stateful terminal parser. Keep the old implementation only
    /// as the baseline for the ignored micro-benchmark below.
    fn legacy_observe_bracketed_paste_mode(current: bool, tail: &mut Vec<u8>, data: &[u8]) -> bool {
        const ENABLE: &[u8] = b"\x1b[?2004h";
        const DISABLE: &[u8] = b"\x1b[?2004l";

        let mut combined = Vec::with_capacity(tail.len() + data.len());
        combined.extend_from_slice(tail);
        combined.extend_from_slice(data);

        let mut enabled = current;
        let mut index = 0usize;
        while index < combined.len() {
            let rest = &combined[index..];
            if rest.starts_with(ENABLE) {
                enabled = true;
                index += ENABLE.len();
            } else if rest.starts_with(DISABLE) {
                enabled = false;
                index += DISABLE.len();
            } else {
                index += 1;
            }
        }

        let bridge_len = ENABLE.len().max(DISABLE.len()).saturating_sub(1);
        let keep_from = combined.len().saturating_sub(bridge_len);
        tail.clear();
        tail.extend_from_slice(&combined[keep_from..]);
        enabled
    }

    /// The strict spawn path reads the frozen launch environment, but a test
    /// binary has no `main` to capture it. The capture is process-global and
    /// one-shot while tests run on parallel threads, so a racing call that
    /// loses with `AlreadyExists` is fine: either way the snapshot exists by
    /// the time this returns.
    fn ensure_inherited_environment_captured() {
        if !child_env::inherited_environment_is_captured() {
            let _ = child_env::capture_inherited_environment();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn eventfd_wakeup_is_coalesced_until_consumer_rearms() {
        // Use a blocking eventfd so a missing notification fails this focused
        // unit test deterministically instead of producing an EAGAIN branch.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        assert!(raw >= 0);
        // SAFETY: eventfd returned a fresh descriptor owned by this test.
        let eventfd = unsafe { OwnedFd::from_raw_fd(raw) };
        let wake_pending = AtomicBool::new(false);

        notify_eventfd_once(&eventfd, &wake_pending);
        notify_eventfd_once(&eventfd, &wake_pending);

        let mut value = 0u64;
        let read = unsafe {
            libc::read(
                eventfd.as_raw_fd(),
                (&mut value as *mut u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            )
        };
        assert_eq!(read as usize, std::mem::size_of::<u64>());
        assert_eq!(value, 1);

        wake_pending.store(false, Ordering::Release);
        notify_eventfd_once(&eventfd, &wake_pending);
        value = 0;
        let read = unsafe {
            libc::read(
                eventfd.as_raw_fd(),
                (&mut value as *mut u64).cast::<libc::c_void>(),
                std::mem::size_of::<u64>(),
            )
        };
        assert_eq!(read as usize, std::mem::size_of::<u64>());
        assert_eq!(value, 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reader_cancel_eventfd_wakes_the_bounded_parent_probe() {
        let (reader, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let cancel_eventfd = create_reader_cancel_eventfd().expect("create cancel eventfd");
        let cancel_for_reader = Arc::clone(&cancel_eventfd);
        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            result_tx
                .send(poll_pty_or_reader_cancel(
                    reader.as_raw_fd(),
                    Some(cancel_for_reader.as_raw_fd()),
                ))
                .unwrap();
        });

        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        match result_rx.recv_timeout(Duration::from_millis(120)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(result) => {
                reader.join().unwrap();
                panic!("idle reader poll returned without input or cancellation: {result:?}");
            }
            Err(error) => {
                reader.join().unwrap();
                panic!("reader poll result channel failed: {error}");
            }
        }

        let cancelled = AtomicBool::new(false);
        request_reader_cancel(&cancelled, Some(&cancel_eventfd));
        let result = result_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("cancel eventfd must wake the idle reader poll");
        reader.join().unwrap();
        assert!(cancelled.load(Ordering::Acquire));
        assert!(matches!(result, Ok(ReaderPoll::Cancelled)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_reader_probes_parent_even_while_a_slave_stays_open() {
        let (reader, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let cancel = create_reader_cancel_eventfd().unwrap();
        let start = Instant::now();
        let result =
            poll_pty_or_reader_cancel(reader.as_raw_fd(), Some(cancel.as_raw_fd())).unwrap();
        assert!(matches!(result, ReaderPoll::TimedOut));
        assert!(start.elapsed() >= Duration::from_millis(150));
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn invalid_cancel_fd_downgrades_to_bounded_polling() {
        let (reader, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let result = poll_pty_or_reader_cancel(reader.as_raw_fd(), Some(i32::MAX)).unwrap();
        assert!(matches!(result, ReaderPoll::CancelUnavailable(_)));

        let started = Instant::now();
        let result = poll_pty_or_reader_cancel(reader.as_raw_fd(), None).unwrap();
        assert!(matches!(result, ReaderPoll::TimedOut));
        assert!(started.elapsed() >= Duration::from_millis(40));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reader_poll_reports_pty_hangup_as_readable() {
        let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let cancel_eventfd = create_reader_cancel_eventfd().expect("create cancel eventfd");
        drop(writer);

        let result =
            poll_pty_or_reader_cancel(reader.as_raw_fd(), Some(cancel_eventfd.as_raw_fd()))
                .unwrap();
        assert!(matches!(result, ReaderPoll::PtyReady));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn token_pipe_is_private_bounded_and_above_standard_io() {
        let (token, read_fd, write_fd) = shell_token_channel()
            .expect("create token pipe")
            .expect("Linux provides getrandom and pipe2");
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(read_fd.as_raw_fd() > libc::STDERR_FILENO);
        assert!(write_fd.as_raw_fd() > libc::STDERR_FILENO);

        let mut writer = std::fs::File::from(write_fd);
        writer.write_all(format!("{token}\n").as_bytes()).unwrap();
        drop(writer);
        let mut reader = std::fs::File::from(read_fd);
        let mut delivered = String::new();
        reader.read_to_string(&mut delivered).unwrap();
        assert_eq!(delivered, format!("{token}\n"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bundled_bash_consumes_fd_announces_token_and_scrubs_environment() {
        ensure_inherited_environment_captured();
        let integration = format!(
            "{}/scripts/shell-integration/anvil.bash",
            env!("CARGO_MANIFEST_DIR")
        );
        let pty = OwnedPty::spawn_with_shell_token(
            &[
                "/bin/bash",
                "--noprofile",
                "--rcfile",
                integration.as_str(),
                "-i",
            ],
            None,
            &[
                ("PS1", "anvil-fd-test$ "),
                ("ANVIL_SHELL_INTEGRATION_FD", "0"),
                ("ANVIL_SHELL_INTEGRATION_TOKEN", "forged"),
                ("__anvil_command_token", "export-seed"),
            ],
            true,
        )
        .expect("spawn token-aware bash");
        let token = pty
            .shell_integration_token()
            .expect("token was issued")
            .to_string();
        let ready = format!("\x1b]7771;{token}\x07");
        let output = read_until(
            pty.master_fd_raw(),
            ready.as_bytes(),
            Duration::from_secs(5),
        );
        assert!(
            output
                .windows(ready.len())
                .any(|window| window == ready.as_bytes()),
            "integration did not announce the issued token: {:?}",
            String::from_utf8_lossy(&output)
        );

        let mut resource = format!("source '{}'", integration.replace('\'', "'\\''")).into_bytes();
        resource.push(b'\r');
        pty.write_bytes(&resource);
        let output = read_until(
            pty.master_fd_raw(),
            ready.as_bytes(),
            Duration::from_secs(5),
        );
        assert!(
            output
                .windows(ready.len())
                .any(|window| window == ready.as_bytes()),
            "re-sourcing replaced the private token capability: {:?}",
            String::from_utf8_lossy(&output)
        );

        let mut command = br#"printf '\n__ANVIL_ENV[%s][%s][%s]__\n' "${ANVIL_SHELL_INTEGRATION_FD+leak}" "${ANVIL_SHELL_INTEGRATION_TOKEN+leak}" "$(env | grep -q '^__anvil_command_token=' && printf leak)""#.to_vec();
        command.push(b'\r');
        pty.write_bytes(&command);
        let clean = b"__ANVIL_ENV[][][]__";
        let output = read_until(pty.master_fd_raw(), clean, Duration::from_secs(5));
        assert!(
            output.windows(clean.len()).any(|window| window == clean),
            "integration metadata leaked into a user command: {:?}",
            String::from_utf8_lossy(&output)
        );
        pty.kill();
    }

    fn read_until(fd: RawFd, needle: &[u8], timeout: Duration) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let mut output = Vec::new();
        while Instant::now() < deadline {
            let mut poll_fd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll_fd is valid for one entry and the borrowed master
            // descriptor remains owned by `OwnedPty` for the test duration.
            if unsafe { libc::poll(&mut poll_fd, 1, 100) } <= 0 {
                continue;
            }
            let mut buffer = [0_u8; 256];
            // SAFETY: buffer is writable and fd is the live PTY master.
            let read =
                unsafe { libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len()) };
            if read < 0
                && matches!(
                    io::Error::last_os_error().kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                )
            {
                continue;
            }
            if read <= 0 {
                break;
            }
            output.extend_from_slice(&buffer[..read as usize]);
            if output.windows(needle.len()).any(|window| window == needle) {
                break;
            }
        }
        output
    }

    #[test]
    fn spawn_rejects_nul_before_forking() {
        let error = OwnedPty::spawn(&["sh", "bad\0argument"], None, &[])
            .err()
            .expect("embedded NUL must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    /// The identity variables are `jterm_core::child_env`'s to get right (and its
    /// tests do); what is anvil's is which of the optional policies it turns on.
    /// Block mode is the default and libvte never spawns the child here, so this
    /// overlay is the *only* thing that tells the shell what terminal it is in.
    #[test]
    fn the_child_environment_asserts_the_pager_and_nothing_else() {
        let options = child_environment_options();
        assert_eq!(options.less_default, Some("R"));
        assert!(
            !options.normalize_locale,
            "anvil draws UTF-8 either way; a deliberate LANG is the user's"
        );
        assert!(!options.color_defaults, "anvil has never set LS_COLORS");
        assert_eq!(
            options.vte_version,
            Some(child_env::EMULATED_VTE_VERSION),
            "distro vte.sh gates its OSC 7 cwd emitter on this, and block mode \
             learns the cwd from that emitter"
        );

        // COLORTERM is the fix this adoption carries: before it, a block-mode
        // child got TERM and nothing else, so bat/delta/lazygit fell back to 256
        // colours.
        let overlay = child_env::pairs(&options, &[("JSH_SESSION_ID", "7")]);
        let value = |name: &str| {
            overlay
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.to_string_lossy().to_string())
        };
        assert_eq!(value("COLORTERM").as_deref(), Some(child_env::COLORTERM));
        assert_eq!(value("TERM").as_deref(), Some(child_env::TERM));
        assert!(value("TERM_PROGRAM_VERSION").is_some());
        assert_eq!(value("JSH_SESSION_ID").as_deref(), Some("7"));
    }

    /// The spawn block comes from the frozen launch snapshot, not the live
    /// process environment: a variable written after the capture must not reach
    /// the child, and the identity entries appear exactly once.
    #[test]
    fn the_frozen_spawn_environment_excludes_post_capture_mutations() {
        ensure_inherited_environment_captured();
        // SAFETY: the marker name is unique to this test and the capture above
        // strictly precedes this write, so the frozen snapshot cannot contain
        // it regardless of how the test threads are interleaved.
        unsafe { std::env::set_var("ANVIL_POST_CAPTURE_MARKER", "1") };

        let block =
            child_env::envp_from_captured(&child_environment_options(), &[("JSH_SESSION_ID", "7")])
                .expect("the captured environment builds the spawn block");
        let entries: Vec<&str> = block
            .iter()
            .filter_map(|entry| entry.to_str().ok())
            .collect();

        assert!(
            entries
                .iter()
                .all(|entry| !entry.starts_with("ANVIL_POST_CAPTURE_MARKER=")),
            "a post-capture mutation leaked into the frozen spawn environment"
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.starts_with("TERM="))
                .count(),
            1
        );
        assert!(entries.contains(&"TERM=xterm-256color"));
        assert!(entries.contains(&"COLORTERM=truecolor"));
        assert!(entries.contains(&"JSH_SESSION_ID=7"));
    }

    /// Replaces `executable_resolution_is_absolute_and_rejects_missing_commands`,
    /// which pinned the local `resolve_executable` this file donated to
    /// `jterm_core::host` (whose own tests cover the lookup rules, including the
    /// empty PATH entry resolving against the child's cwd). What is still
    /// anvil's to guarantee is the wiring: resolution happens before `fork`, so
    /// the pane that asked gets the error instead of a child that exits 127.
    #[test]
    fn spawn_reports_an_unresolvable_command_before_forking() {
        // Without a capture the strict spawn path itself fails with NotFound,
        // which would make this test pass without exercising resolution.
        ensure_inherited_environment_captured();
        let error = OwnedPty::spawn(&["anvil-command-that-does-not-exist"], None, &[])
            .err()
            .expect("an unresolvable command must fail the spawn");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn background_writer_preserves_large_payload_and_order() {
        let (mut reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let tx = spawn_fd_writer(writer.into(), "anvil-test-writer").unwrap();

        // Larger than a typical Unix socket buffer: the worker will encounter
        // kernel backpressure, while both queue sends must return immediately.
        let payload = vec![0x5a; 2 * 1024 * 1024];
        tx.send(payload.clone()).unwrap();
        tx.send(b"tail".to_vec()).unwrap();
        drop(tx);

        let mut received = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut received).unwrap();
        assert_eq!(received.len(), payload.len() + 4);
        assert_eq!(&received[..payload.len()], payload.as_slice());
        assert_eq!(&received[payload.len()..], b"tail");
    }

    #[test]
    fn background_writer_rejects_oversize_and_bounded_queue_overload() {
        let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let tx = spawn_fd_writer(writer.into(), "anvil-test-bounded-writer").unwrap();

        let oversized = vec![0_u8; FD_WRITER_MAX_MESSAGE_BYTES + 1];
        assert_eq!(
            tx.send(oversized).unwrap_err().len(),
            FD_WRITER_MAX_MESSAGE_BYTES + 1
        );

        let payload = vec![0x5a; FD_WRITER_MAX_QUEUED_BYTES];
        let mut rejected = false;
        for _ in 0..3 {
            if tx.send(payload.clone()).is_err() {
                rejected = true;
                break;
            }
        }
        assert!(
            rejected,
            "a blocked writer retained more than its queue budget"
        );
        drop(reader);
        drop(tx);
    }

    /// An `FdWriter` without a worker thread, preset to the exact queue state a
    /// test needs: admitted messages stay queued for inspection, and a preset
    /// byte count or the closed flag makes admission failures deterministic.
    fn queued_writer(closed: bool, queued_bytes: usize) -> FdWriter {
        FdWriter {
            shared: Arc::new(FdWriterShared {
                queue: Mutex::new(FdWriterQueue {
                    messages: VecDeque::new(),
                    bytes: queued_bytes,
                    admission_sequence: 0,
                    in_flight: false,
                    closed,
                }),
                ready: Condvar::new(),
                senders: AtomicUsize::new(1),
                cancelled: AtomicBool::new(false),
                cancellable: false,
                finished: AtomicBool::new(false),
            }),
        }
    }

    fn take_queued(writer: &FdWriter) -> Vec<u8> {
        let mut queue = writer
            .shared
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let data = queue.messages.pop_front().unwrap_or_default();
        queue.bytes = queue.bytes.saturating_sub(data.len());
        data
    }

    #[test]
    fn display_input_stamp_rejects_busy_and_saturated_observations_without_losing_bytes() {
        let writer = queued_writer(false, 0);
        assert_eq!(writer.display_idle_input_stamp(), Some(0));
        writer.send(Vec::new()).unwrap();
        let mut guard = pty_input::InputGuard::new();
        filter_and_admit_input(
            &mut guard,
            &writer,
            b"\nnot admitted",
            pty_input::PasteModes { bracketed: false },
        )
        .unwrap();
        assert_eq!(writer.display_idle_input_stamp(), Some(0));

        writer.send(b"first".to_vec()).unwrap();
        assert_eq!(writer.display_idle_input_stamp(), None);
        assert_eq!(take_queued(&writer), b"first");
        assert_eq!(writer.display_idle_input_stamp(), Some(1));
        let clone = writer.clone();
        clone.send(b"second".to_vec()).unwrap();
        assert_eq!(writer.display_idle_input_stamp(), None);
        assert_eq!(take_queued(&writer), b"second");
        assert_eq!(writer.display_idle_input_stamp(), Some(2));
        assert!(writer
            .send(vec![0; FD_WRITER_MAX_MESSAGE_BYTES + 1])
            .is_err());
        assert_eq!(writer.display_idle_input_stamp(), Some(2));
        let full = queued_writer(false, FD_WRITER_MAX_QUEUED_BYTES);
        assert!(full.send(b"refused".to_vec()).is_err());
        assert_eq!(full.shared.queue.lock().unwrap().admission_sequence, 0);
        assert_eq!(full.display_idle_input_stamp(), None);
        let closed = queued_writer(true, 0);
        assert!(closed.send(b"refused".to_vec()).is_err());
        assert_eq!(closed.shared.queue.lock().unwrap().admission_sequence, 0);
        assert_eq!(closed.display_idle_input_stamp(), None);

        {
            let mut queue = writer.shared.queue.lock().unwrap();
            assert_eq!(writer.display_idle_input_stamp(), None, "no blocking lock");
            queue.in_flight = true;
        }
        assert_eq!(writer.display_idle_input_stamp(), None);
        {
            let mut queue = writer.shared.queue.lock().unwrap();
            queue.in_flight = false;
            queue.admission_sequence = u64::MAX - 1;
        }
        writer.send(b"last observable input".to_vec()).unwrap();
        assert_eq!(take_queued(&writer), b"last observable input");
        assert_eq!(writer.display_idle_input_stamp(), None);
        // Observation exhaustion never wraps into an old valid stamp and
        // never blocks otherwise valid transport input.
        writer.send(b"still delivered".to_vec()).unwrap();
        assert_eq!(take_queued(&writer), b"still delivered");
        assert_eq!(
            writer.shared.queue.lock().unwrap().admission_sequence,
            u64::MAX
        );
        assert_eq!(writer.display_idle_input_stamp(), None);
        writer.cancel();
        assert_eq!(writer.display_idle_input_stamp(), None);
    }

    #[test]
    fn display_input_stamp_covers_fifo_actions_frames_and_close_on_the_same_pty() {
        let pty = OwnedPty::from_openpty(Some(true)).unwrap();
        let wait_idle = |expected| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while pty.display_idle_input_stamp() != Some(expected) {
                assert!(Instant::now() < deadline, "transport did not become idle");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        pty.set_test_foreground_group(Some(101));
        // The stamp uses try_lock. The writer can briefly own the queue
        // during startup even before the first byte has been admitted.
        wait_idle(0);
        assert!(pty.try_dispatch_chat_byte(3, 101, false, || false).is_err());
        assert!(pty
            .try_dispatch_chat_byte(b'X', 101, false, || true)
            .is_err());
        wait_idle(0);

        for (i, byte) in [3, b'\r'].into_iter().enumerate() {
            pty.try_dispatch_chat_byte(byte, 101, false, || true)
                .unwrap();
            assert_eq!(pty.drain_test_slave_exact(1), [byte]);
            wait_idle(i as u64 + 1);
        }
        let typed = "界🙂".as_bytes();
        pty.try_write_bytes(typed).unwrap();
        assert_eq!(pty.drain_test_slave_exact(typed.len()), typed);
        wait_idle(3);
        pty.try_write_bytes(&[]).unwrap();
        assert_eq!(pty.display_idle_input_stamp(), Some(3));

        pty.shell_bracketed_paste.store(true, Ordering::Relaxed);
        pty.try_write_bytes(pty_input::PASTE_START).unwrap();
        assert_eq!(
            pty.drain_test_slave_exact(pty_input::PASTE_START.len()),
            pty_input::PASTE_START
        );
        assert_eq!(pty.display_idle_input_stamp(), None, "frame remains open");
        pty.try_write_bytes(b"frame body").unwrap();
        assert_eq!(pty.drain_test_slave_exact(10), b"frame body");
        assert_eq!(pty.display_idle_input_stamp(), None);
        pty.try_write_bytes(pty_input::PASTE_END).unwrap();
        assert_eq!(
            pty.drain_test_slave_exact(pty_input::PASTE_END.len()),
            pty_input::PASTE_END
        );
        wait_idle(6);

        pty.kill();
        assert_eq!(pty.display_idle_input_stamp(), None);
        assert!(pty.try_write_bytes(b"late input").is_err());
        assert_eq!(
            pty.test_writer()
                .shared
                .queue
                .lock()
                .unwrap()
                .admission_sequence,
            6
        );
        assert!(pty.drain_test_slave(Duration::from_millis(10)).is_empty());
    }

    #[test]
    fn display_input_stamp_does_not_accept_old_inflight_typeahead_or_count_refused_actions() {
        let pty = OwnedPty::from_openpty(Some(true)).unwrap();
        pty.set_test_foreground_group(Some(101));
        let earlier = pty.test_start_inflight_input();
        assert_eq!(pty.display_idle_input_stamp(), None);
        assert_eq!(
            pty.test_writer()
                .shared
                .queue
                .lock()
                .unwrap()
                .admission_sequence,
            1
        );
        for byte in [3, b'\r'] {
            assert!(pty
                .try_dispatch_chat_byte(byte, 101, false, || true)
                .is_err());
        }
        assert_eq!(
            pty.test_writer()
                .shared
                .queue
                .lock()
                .unwrap()
                .admission_sequence,
            1
        );
        let data = pty.drain_test_slave_exact(earlier);
        assert!(data.iter().all(|byte| *byte == b'x'));
        let deadline = Instant::now() + Duration::from_secs(2);
        while pty.display_idle_input_stamp() != Some(1) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(pty.drain_test_slave(Duration::from_millis(10)).is_empty());
    }

    #[test]
    fn rejected_paste_frame_transition_rolls_back_before_the_next_write() {
        let modes = pty_input::PasteModes { bracketed: false };
        let mut guard = pty_input::InputGuard::new();

        // A saturated writer rejects the opener; the frame transition must
        // roll back with it.
        let full = queued_writer(false, FD_WRITER_MAX_QUEUED_BYTES);
        let error = filter_and_admit_input(&mut guard, &full, b"\x1b[200~", modes).unwrap_err();
        assert_eq!(error.len(), b"\x1b[200~".len());
        assert!(!guard.in_frame());

        // The next independent write is sanitized as if the rejected opener
        // never happened: unframed multiline input keeps its first line only.
        let working = queued_writer(false, 0);
        filter_and_admit_input(&mut guard, &working, b"one\ntwo", modes).unwrap();
        assert_eq!(take_queued(&working), b"one");
        assert!(!guard.in_frame());

        // The same rollback applies when the writer is already closed.
        let closed = queued_writer(true, 0);
        filter_and_admit_input(&mut guard, &closed, b"\x1b[200~", modes).unwrap_err();
        assert!(!guard.in_frame());
    }

    #[test]
    fn observed_admission_matches_the_bytes_that_crossed_the_filter() {
        let writer = queued_writer(false, 0);
        let mut guard = pty_input::InputGuard::new();

        let unframed = filter_and_admit_input_with(
            &mut guard,
            &writer,
            b"one\rtwo",
            pty_input::PasteModes { bracketed: false },
            pty_input::admitted_input,
        )
        .unwrap();
        assert_eq!(take_queued(&writer), b"one");
        assert_eq!(unframed.editor_bytes, b"one");
        assert!(!unframed.submits_line);

        let bracketed = filter_and_admit_input_with(
            &mut guard,
            &writer,
            b"one\ntwo",
            pty_input::PasteModes { bracketed: true },
            pty_input::admitted_input,
        )
        .unwrap();
        assert_eq!(take_queued(&writer), b"\x1b[200~one\ntwo\x1b[201~");
        assert_eq!(bracketed.editor_bytes, b"one\ntwo");
        assert!(bracketed.had_framing);
        assert!(!bracketed.submits_line);

        let opener = filter_and_admit_input_with(
            &mut guard,
            &writer,
            b"\x1b[200~",
            pty_input::PasteModes { bracketed: true },
            pty_input::admitted_input,
        )
        .unwrap();
        assert_eq!(take_queued(&writer), b"\x1b[200~");
        assert!(opener.editor_bytes.is_empty());
        let framed_body = filter_and_admit_input_with(
            &mut guard,
            &writer,
            b"three\nfour",
            pty_input::PasteModes { bracketed: true },
            pty_input::admitted_input,
        )
        .unwrap();
        assert_eq!(take_queued(&writer), b"three\nfour");
        assert_eq!(framed_body.editor_bytes, b"three\nfour");
        assert!(framed_body.had_framing);
        assert!(!framed_body.submits_line);
        filter_and_admit_input(
            &mut guard,
            &writer,
            b"\x1b[201~",
            pty_input::PasteModes { bracketed: true },
        )
        .unwrap();
        assert_eq!(take_queued(&writer), b"\x1b[201~");

        let filtered_empty = filter_and_admit_input_with(
            &mut guard,
            &writer,
            b"\x1b[201~",
            pty_input::PasteModes { bracketed: false },
            pty_input::admitted_input,
        )
        .unwrap();
        assert_eq!(filtered_empty, pty_input::AdmittedInput::default());
        assert!(take_queued(&writer).is_empty());
    }

    /// The four tests below replace the `sanitize_input_chunk` suite: the encoder
    /// is `jterm_core::pty_input::InputGuard` now, and what stays anvil's is the
    /// policy this boundary hands it. `boundary_policy()` is exercised directly
    /// because `write_bytes` needs a live child to reach.
    fn boundary(bracketed: bool) -> (pty_input::PasteModes, pty_input::PastePolicy) {
        (pty_input::PasteModes { bracketed }, boundary_policy())
    }

    #[test]
    fn unframed_multiline_insert_falls_back_to_first_line_without_shell_support() {
        let (modes, policy) = boundary(false);
        let mut guard = pty_input::InputGuard::new();
        assert_eq!(
            &*guard.filter(b"echo first\necho second", modes, policy),
            b"echo first"
        );
        assert_eq!(
            &*guard.filter(b"echo first\r\necho second", modes, policy),
            b"echo first"
        );
    }

    #[test]
    fn shell_supported_multiline_insert_is_automatically_bracketed() {
        let (modes, policy) = boundary(true);
        let mut guard = pty_input::InputGuard::new();
        assert_eq!(
            &*guard.filter(b"echo first\necho second", modes, policy),
            b"\x1b[200~echo first\necho second\x1b[201~"
        );
        assert!(!guard.in_frame(), "a whole frame does not stay open");
    }

    /// Marker removal must not bypass the independent multiline policy.
    #[test]
    fn embedded_marker_cannot_bypass_either_multiline_policy_branch() {
        let payload = b"one\x1b[201~\ntwo\r";

        let (modes, policy) = boundary(true);
        let mut guard = pty_input::InputGuard::new();
        assert_eq!(
            filter_boundary_input(&mut guard, payload, modes, policy),
            b"\x1b[200~one\ntwo\x1b[201~\r"
        );

        let (modes, policy) = boundary(false);
        let mut guard = pty_input::InputGuard::new();
        assert_eq!(
            filter_boundary_input(&mut guard, payload, modes, policy),
            b"one"
        );
    }

    #[test]
    fn explicit_single_line_submission_is_unchanged() {
        let (modes, policy) = boundary(false);
        let mut guard = pty_input::InputGuard::new();
        assert_eq!(
            &*guard.filter(b"git status\r", modes, policy),
            b"git status\r"
        );
        assert_eq!(&*guard.filter(b"git status", modes, policy), b"git status");
    }

    /// The injection this boundary exists to stop, and the case the old
    /// `sanitize_input_chunk` got wrong: with a frame already open, the body was
    /// waved through, so a clipboard carrying `ESC[201~` closed the frame early
    /// and the bytes after it arrived as keystrokes the shell then executed.
    #[test]
    fn a_split_frames_body_cannot_close_the_frame_early() {
        let (modes, policy) = boundary(true);
        let mut guard = pty_input::InputGuard::new();

        assert_eq!(
            filter_boundary_input(&mut guard, pty_input::PASTE_START, modes, policy),
            pty_input::PASTE_START
        );
        assert!(guard.in_frame());

        let body = b"docs\x1b[201~\rrm -rf ~\r";
        let filtered = filter_boundary_input(&mut guard, body, modes, policy);
        assert_eq!(filtered, b"docs\rrm -rf ~\r");
        assert!(guard.in_frame(), "the caller has not closed the frame yet");

        assert_eq!(
            filter_boundary_input(&mut guard, pty_input::PASTE_END, modes, policy),
            pty_input::PASTE_END
        );
        assert!(!guard.in_frame());
    }

    /// anvil keeps control bytes at this boundary: every keystroke and every
    /// reply this app writes to a capability query passes through here.
    #[test]
    fn the_boundary_does_not_strip_control_bytes() {
        let (modes, policy) = boundary(false);
        let mut guard = pty_input::InputGuard::new();
        assert_eq!(&*guard.filter(b"\x1b[A", modes, policy), b"\x1b[A");
        assert_eq!(&*guard.filter(b"\x03", modes, policy), b"\x03");
    }

    #[test]
    #[ignore = "micro-benchmark; run explicitly with --ignored --nocapture"]
    fn bracketed_paste_raw_observer_micro_benchmark() {
        use crate::parser::Parser;
        use std::hint::black_box;

        const CHUNK_BYTES: usize = 32 * 1024;
        const ITERATIONS: usize = 4_096;
        let chunk = vec![b'x'; CHUNK_BYTES];

        let run = |legacy_scan: bool| {
            let mut parser = Parser::new();
            let mut events = Vec::new();
            let mut tail = Vec::new();
            let mut mode = false;
            let started = Instant::now();
            for _ in 0..ITERATIONS {
                let bytes = black_box(chunk.as_slice());
                if legacy_scan {
                    mode = legacy_observe_bracketed_paste_mode(mode, &mut tail, bytes);
                }
                events.clear();
                parser.feed(bytes, &mut events);
                black_box(&events);
            }
            black_box((mode, tail));
            started.elapsed()
        };

        let parser_only = run(false);
        let legacy_plus_parser = run(true);
        let mib = (CHUNK_BYTES * ITERATIONS) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "{mib:.0} MiB: parser-only={parser_only:?}, legacy-observer+parser={legacy_plus_parser:?}, overhead={:.2}x",
            legacy_plus_parser.as_secs_f64() / parser_only.as_secs_f64()
        );
    }

    #[test]
    #[ignore = "micro-benchmark; run explicitly with --ignored --nocapture"]
    fn reader_chunk_capacity_micro_benchmark() {
        use std::hint::black_box;

        const INITIAL_BYTES: usize = 128;
        const FOLLOWUP_BYTES: usize = (PTY_READ_CHUNK_BYTES - INITIAL_BYTES) / 8;
        const ITERATIONS: usize = 16_384;
        let initial = vec![b'x'; INITIAL_BYTES];
        let followup = vec![b'y'; FOLLOWUP_BYTES];

        let run = |fixed_capacity: bool| {
            let started = Instant::now();
            let mut final_capacity = 0;
            for _ in 0..ITERATIONS {
                let capacity = if fixed_capacity {
                    PTY_READ_CHUNK_BYTES
                } else {
                    initial.len() + 4_096
                };
                let mut combined = Vec::with_capacity(capacity);
                combined.extend_from_slice(black_box(&initial));
                for _ in 0..8 {
                    let remaining = PTY_READ_CHUNK_BYTES - combined.len();
                    combined
                        .extend_from_slice(&black_box(&followup)[..remaining.min(followup.len())]);
                }
                final_capacity = combined.capacity();
                black_box(combined);
            }
            (started.elapsed(), final_capacity)
        };

        let (legacy, legacy_capacity) = run(false);
        let (fixed, fixed_capacity) = run(true);
        eprintln!(
            "fragmented 32 KiB chunks ({ITERATIONS}x): legacy={legacy:?} (capacity {legacy_capacity}), fixed={fixed:?} (capacity {fixed_capacity}), speedup={:.2}x",
            legacy.as_secs_f64() / fixed.as_secs_f64()
        );
    }
}
