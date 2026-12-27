// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! Linux phone adapter. Only the local, explicitly started broker listens.
//! The GUI keeps its PTY, attachment checks, frame clock and input queue.
//! One worker per process discovers a same-uid broker in XDG_RUNTIME_DIR.
//! The network, credentials and HTML always stay outside the GUI process.
mod screen;
pub(crate) mod wire;
pub(crate) use wire::{App, Reply};

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering},
    mpsc, Arc, Mutex, OnceLock, Weak,
};
use std::time::{Duration, Instant};
use wire::{Input, Pane, Request};

const RESPONSE_LIMIT: Duration = Duration::from_millis(900);
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(2);

struct Slot {
    pane: Pane,
    pending: Mutex<Option<Job>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

type Directory = Mutex<Vec<Weak<Slot>>>;

// One worker owns a single local stream. Odd values are live, and a
// reconnect never observes a previous broker's completed-card buffer.
static CONNECTION: AtomicU64 = AtomicU64::new(0);

struct Connected;

impl Drop for Connected {
    fn drop(&mut self) {
        CONNECTION.fetch_add(1, Ordering::Release);
    }
}

#[allow(dead_code)] // GTK Block and Chat have a separate completed-card view.
pub(crate) fn connection() -> Option<u64> {
    let epoch = CONNECTION.load(Ordering::Acquire);
    (epoch & 1 != 0).then_some(epoch)
}

#[derive(Default)]
pub(crate) struct Portal(Option<Arc<Slot>>);

impl Portal {
    pub(crate) fn new(app: App, wake: impl Fn() + Send + Sync + 'static) -> Self {
        static DIRECTORY: OnceLock<Option<Directory>> = OnceLock::new();
        static NUMBER: AtomicU32 = AtomicU32::new(1);
        let mode = std::env::var_os("JTERM_REMOTE");
        let writable = match mode.as_deref().and_then(|s| s.to_str()) {
            Some("read") => false,
            None if mode.is_none() => true,
            Some("on") => true,
            _ => return Self::default(),
        };
        let Some(directory) = DIRECTORY.get_or_init(|| {
            // The desktop safe-mode entry points keep optional integrations
            // off. Arguments following a command belong to its child.
            if std::env::args_os()
                .skip(1)
                .take_while(|arg| arg != "--" && arg != "--execute" && arg != "-e")
                .any(|arg| arg == "--safe-mode")
            {
                return None;
            }
            let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
            if !runtime.is_absolute() || !private_directory(&runtime) {
                return None;
            }
            std::thread::Builder::new()
                .name("jterm-local-share".into())
                .spawn(move || {
                    let Some(directory) = DIRECTORY.wait() else {
                        return;
                    };
                    loop {
                        let _ = connect(&runtime, app, directory);
                        std::thread::sleep(DISCOVERY_INTERVAL);
                    }
                })
                .ok()?;
            Some(Mutex::new(Vec::new()))
        }) else {
            return Self::default();
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let label = std::env::var("JTERM_REMOTE_LABEL")
            .unwrap_or_default()
            .chars()
            .filter(|c| !wire::unsafe_character(*c))
            .take(32)
            .collect();
        let slot = Arc::new(Slot {
            pane: Pane {
                id,
                app,
                label,
                pid: std::process::id(),
                number: NUMBER.fetch_add(1, Ordering::Relaxed),
                writable,
            },
            pending: Mutex::new(None),
            wake: Box::new(wake),
        });
        let mut slots = directory.lock().unwrap();
        slots.retain(|p| p.strong_count() > 0);
        if slots.len() >= wire::MAX_PANES {
            return Self::default();
        }
        slots.push(Arc::downgrade(&slot));
        Self(Some(slot))
    }

    /// Take at most one operation. All terminal access happens on its owner.
    pub(crate) fn take(&self) -> Option<Job> {
        self.0.as_ref()?.pending.lock().ok()?.take()
    }
}

pub(crate) struct Job {
    request: Request,
    reply: mpsc::SyncSender<Reply>,
    deadline: Instant,
    writable: bool,
}

impl Job {
    /// A frame binds input to the live view generation. An old tab, a parked
    /// view or a late wake must never send bytes into the current selection.
    pub(crate) fn answer(
        self,
        generation: u32,
        can_write: bool,
        handle: impl FnOnce(Option<&Input>) -> Reply,
    ) {
        let writable = self.writable && can_write;
        let result = if Instant::now() >= self.deadline {
            Reply::Busy
        } else {
            match self.request {
                Request::List => Reply::Invalid,
                Request::Read { known, .. } => match handle(None) {
                    Reply::Frame { mut frame } => {
                        frame.generation = generation;
                        frame.writable = writable;
                        frame.finish(&known)
                    }
                    other => other,
                },
                Request::Write {
                    generation: expected,
                    input,
                    ..
                } => {
                    if expected != generation {
                        Reply::Gone
                    } else if !writable {
                        Reply::ReadOnly
                    } else if !input.valid() {
                        Reply::Invalid
                    } else {
                        handle(Some(&input))
                    }
                }
            }
        };
        let _ = self.reply.try_send(result);
    }

    #[allow(dead_code)] // Not all toolkits can retire a request before dispatch.
    pub(crate) fn reject(self, reply: Reply) {
        let _ = self.reply.try_send(reply);
    }
}

fn private_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0
    })
}

fn connect(runtime: &Path, app: App, directory: &Directory) -> io::Result<()> {
    let dir = runtime.join(wire::SOCKET_DIR);
    let path = dir.join(format!("{}.sock", app.name()));
    if !private_directory(&dir)
        || !private_directory(runtime)
        || !std::fs::symlink_metadata(&path).is_ok_and(|m| {
            m.file_type().is_socket()
                && m.uid() == unsafe { libc::geteuid() }
                && m.mode() & 0o077 == 0
        })
    {
        return Ok(());
    }
    let mut stream = UnixStream::connect(path)?;
    if wire::peer(&stream)?.0 != unsafe { libc::geteuid() } {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    CONNECTION.fetch_add(1, Ordering::Release);
    let _connected = Connected;
    loop {
        let request: Request = wire::receive(&mut stream, wire::MAX_REQUEST)?;
        let reply = dispatch(directory, request);
        wire::send(&mut stream, &reply, wire::MAX_REPLY)?;
    }
}

fn dispatch(directory: &Directory, request: Request) -> Reply {
    if !request.valid() {
        return Reply::Invalid;
    }
    let slot = {
        let mut slots = directory.lock().unwrap();
        slots.retain(|p| p.strong_count() > 0);
        let mut live = slots.iter().filter_map(Weak::upgrade);
        match &request {
            Request::List => {
                return Reply::Catalog {
                    panes: live.map(|slot| slot.pane.clone()).collect(),
                }
            }
            Request::Read { pane, .. } | Request::Write { pane, .. } => {
                live.find(|slot| &slot.pane.id == pane)
            }
        }
    };
    let Some(slot) = slot else { return Reply::Gone };
    let (reply, result) = mpsc::sync_channel(1);
    let deadline = Instant::now() + RESPONSE_LIMIT;
    *slot.pending.lock().unwrap() = Some(Job {
        request,
        reply,
        deadline,
        writable: slot.pane.writable,
    });
    (slot.wake)();
    match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(reply) => reply,
        Err(_) => {
            if slot.pending.lock().unwrap().take().is_some() {
                Reply::Busy
            } else {
                // A GUI that has already claimed the job may have written it.
                Reply::Unconfirmed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::Key;

    #[test]
    fn retired_and_read_only_views_never_admit_writes() {
        for (generation, writable, local, expired) in [
            (8, true, true, false),
            (7, false, true, false),
            (7, true, false, false),
            (7, true, true, true),
        ] {
            let (reply, result) = mpsc::sync_channel(1);
            let job = Job {
                request: Request::Write {
                    pane: "a".repeat(32),
                    generation: 7,
                    input: Input::Key { key: Key::Enter },
                },
                reply,
                writable,
                deadline: Instant::now()
                    + if expired {
                        Duration::ZERO
                    } else {
                        RESPONSE_LIMIT
                    },
            };
            job.answer(generation, local, |_| panic!("unexpected write"));
            assert!(matches!(
                result.recv().unwrap(),
                Reply::Gone | Reply::Busy | Reply::ReadOnly
            ));
        }
    }
}
