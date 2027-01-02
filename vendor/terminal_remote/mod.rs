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
    view: Arc<Mutex<View>>,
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
            view: Arc::default(),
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

    /// An owner uses the actual new slot as the receipt. An attachment,
    /// title, focus change or catalog difference is not a receipt.
    pub(crate) fn id(&self) -> Option<&str> {
        self.0.as_ref().map(|slot| slot.pane.id.as_str())
    }

    /// Take at most one operation. All terminal access happens on its owner.
    #[allow(dead_code)] // Iced routes writes through take_after_output.
    pub(crate) fn take(&self) -> Option<Job> {
        self.0.as_ref()?.pending.lock().ok()?.take()
    }

    /// Iced delivers PTY output and phone wakeups on separate streams. Do
    /// not claim a write until all batches already published at dispatch
    /// have reached the parser. An unclaimed timeout remains cancellable.
    #[allow(dead_code)]
    pub(crate) fn take_after_output(
        &self,
        published: &AtomicU64,
        applied: u64,
        resume_at: &mut Option<u64>,
    ) -> Option<Job> {
        *resume_at = None;
        self.0.as_ref()?.pending.lock().ok()?.take_if(|job| {
            if job.is_write() {
                let end = *job
                    .output_end
                    .get_or_insert_with(|| published.load(Ordering::Acquire));
                if applied < end {
                    *resume_at = Some(end);
                    return false;
                }
            }
            true
        })
    }

    /// A passive frame poll can skip the toolkit's input and repaint pass.
    /// Leave writes queued for the normal owner path.
    #[allow(dead_code)] // Used by the Iced frontend.
    pub(crate) fn take_read(&self) -> Option<Job> {
        self.0
            .as_ref()?
            .pending
            .lock()
            .ok()?
            .take_if(|job| matches!(job.request, Request::Read { .. } | Request::History { .. }))
    }
}

// A pane UUID survives broker restarts so a phone can find the same PTY.
// The wire generation must not: a gateway behind a relay may never see a
// short local disconnect. Publish a new serial for each distinct binding.
#[derive(Default)]
struct View {
    binding: Option<(u64, u32, bool)>,
    serial: u32,
    alternate: bool,
    codex: Option<wire::CodexView>,
}

impl View {
    fn publish(
        &mut self,
        epoch: u64,
        generation: u32,
        writable: bool,
        alternate: bool,
    ) -> Option<u32> {
        let binding = Some((epoch, generation, writable));
        if self.binding != binding {
            self.binding = None;
            self.serial = self.serial.checked_add(1)?;
            self.binding = binding;
        }
        self.alternate = alternate;
        Some(self.serial)
    }

    fn permits(&self, epoch: u64, generation: u32, expected: u32) -> bool {
        self.matches(epoch, generation, true, expected)
    }

    fn matches(&self, epoch: u64, generation: u32, writable: bool, expected: u32) -> bool {
        self.serial == expected && self.binding == Some((epoch, generation, writable))
    }
}

/// Bind the command to the last live frame, even when the phone or the
/// relay predates screen-aware input. Check this at the PTY owner: a full-
/// screen program may have exited since the most recent screen poll.
pub(crate) struct LiveWrite<'a> {
    pub input: &'a Input,
    pub alternate: bool,
}

pub(crate) struct Job {
    epoch: u64,
    view: Arc<Mutex<View>>,
    request: Request,
    reply: mpsc::SyncSender<Reply>,
    deadline: Instant,
    writable: bool,
    output_end: Option<u64>,
}

impl Job {
    #[allow(dead_code)] // Only native event loops separate pre-paint writes.
    pub(crate) fn is_write(&self) -> bool {
        matches!(self.request, Request::Write { .. })
    }

    pub(crate) fn tab(&self) -> Option<(&str, wire::Start)> {
        match &self.request {
            Request::Open {
                target: wire::OpenTarget::Tab { pane },
                start,
            } => Some((pane, *start)),
            _ => None,
        }
    }

    /// The UI must find the original live slot again, including when a
    /// toolkit hands the request to a second event loop. Never synthesize
    /// a keyboard shortcut or run anything in the source PTY.
    pub(crate) fn open_tab(self, launch: impl FnOnce(&str, wire::Start) -> Result<String, Reply>) {
        let reply = if !self.writable {
            Reply::ReadOnly
        } else if Instant::now() >= self.deadline {
            Reply::Busy
        } else if connection() != Some(self.epoch) {
            Reply::Gone
        } else if let Some((source, start)) = self.tab() {
            match launch(source, start) {
                Ok(pane) if pane != source && wire::valid_pane(&pane) => Reply::Opened { pane },
                Ok(_) => Reply::Unconfirmed,
                Err(reply) => reply,
            }
        } else {
            Reply::Invalid
        };
        let _ = self.reply.try_send(reply);
    }

    pub(crate) fn wants_codex(&self) -> bool {
        matches!(self.request, Request::Read { codex: true, .. })
    }

    /// Only page requests allocate. Pass this to the existing owner-side
    /// reader; neither live frames nor input should capture a history page.
    pub(crate) fn history_cursor(&self) -> Option<String> {
        match &self.request {
            Request::History { cursor, .. } => Some(cursor.clone()),
            _ => None,
        }
    }

    /// A frame binds input to the live view generation. An old tab, a parked
    /// view or a late wake must never send bytes into the current selection.
    pub(crate) fn answer(
        self,
        generation: u32,
        can_write: bool,
        handle: impl FnOnce(Option<LiveWrite<'_>>) -> Reply,
    ) {
        let writable = self.writable && can_write;
        let result = if Instant::now() >= self.deadline {
            Reply::Busy
        } else {
            match self.request {
                Request::List | Request::Open { .. } => Reply::Invalid,
                Request::Read {
                    known,
                    pages,
                    codex,
                    ..
                } => match handle(None) {
                    Reply::Frame { mut frame } => {
                        if !codex {
                            frame.codex = None;
                        }
                        let mut view = self.view.lock().unwrap();
                        view.codex = frame.codex.as_deref().cloned();
                        let serial =
                            view.publish(self.epoch, generation, writable, frame.alternate);
                        if let Some(serial) = serial {
                            frame.generation = serial;
                            frame.writable = writable;
                            if !pages {
                                frame.history_cursor.clear();
                            }
                            frame.finish(&known)
                        } else {
                            Reply::Gone
                        }
                    }
                    other => other,
                },
                Request::History {
                    generation: expected,
                    ..
                } => {
                    // A historical read may follow a read-only live frame.
                    // It may never establish or refresh a write binding.
                    if self
                        .view
                        .lock()
                        .unwrap()
                        .matches(self.epoch, generation, writable, expected)
                    {
                        match handle(None) {
                            Reply::History(page) if page.valid() => Reply::History(page),
                            other @ (Reply::Expired | Reply::Busy | Reply::Gone) => other,
                            _ => Reply::Invalid,
                        }
                    } else {
                        Reply::Gone
                    }
                }
                Request::Write {
                    generation: expected,
                    input,
                    ..
                } => {
                    if !writable {
                        Reply::ReadOnly
                    } else if !input.valid() {
                        Reply::Invalid
                    } else {
                        let view = self.view.lock().unwrap();
                        let available = match &input {
                            Input::Codex { action } => {
                                view.codex.as_ref().is_some_and(|cx| cx.permits(action))
                            }
                            _ => true,
                        };
                        if available && view.permits(self.epoch, generation, expected) {
                            let alternate = view.alternate;
                            drop(view);
                            handle(Some(LiveWrite {
                                input: &input,
                                alternate,
                            }))
                        } else {
                            Reply::Gone
                        }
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
    let epoch = CONNECTION.fetch_add(1, Ordering::Release).wrapping_add(1);
    let _connected = Connected;
    loop {
        let request: Request = wire::receive(&mut stream, wire::MAX_REQUEST)?;
        let reply = dispatch(directory, request, epoch);
        wire::send(&mut stream, &reply, wire::MAX_REPLY)?;
    }
}

fn dispatch(directory: &Directory, request: Request, epoch: u64) -> Reply {
    if !request.valid() {
        return Reply::Invalid;
    }
    let slot = {
        let mut slots = directory.lock().unwrap();
        slots.retain(|p| p.strong_count() > 0);
        let mut live = slots.iter().filter_map(Weak::upgrade);
        match &request {
            command if command.wants_workspace() => {
                let panes: Vec<_> = live.map(|slot| slot.pane.clone()).collect();
                let tabs: Vec<_> = panes
                    .iter()
                    .filter(|p| p.writable)
                    .map(|p| p.id.clone())
                    .collect();
                return Reply::Workspace {
                    panes,
                    windows: vec![],
                    chords: if command.wants_chords() {
                        tabs.clone()
                    } else {
                        vec![]
                    },
                    tabs,
                };
            }
            command if command.is_catalog() => {
                return Reply::Catalog {
                    panes: live.map(|slot| slot.pane.clone()).collect(),
                }
            }
            Request::List => unreachable!(),
            // Windows belong to the computer's explicit local policy.
            Request::Open {
                target: wire::OpenTarget::Window { .. },
                ..
            } => return Reply::Invalid,
            Request::Open {
                target: wire::OpenTarget::Tab { pane },
                ..
            }
            | Request::Read { pane, .. }
            | Request::History { pane, .. }
            | Request::Write { pane, .. } => live.find(|slot| &slot.pane.id == pane),
        }
    };
    let Some(slot) = slot else { return Reply::Gone };
    let opening = matches!(request, Request::Open { .. });
    if opening && !slot.pane.writable {
        return Reply::ReadOnly;
    }
    let writing = opening || matches!(request, Request::Write { .. });
    let (reply, result) = mpsc::sync_channel(1);
    let deadline = Instant::now() + RESPONSE_LIMIT;
    *slot.pending.lock().unwrap() = Some(Job {
        view: slot.view.clone(),
        epoch,
        request,
        reply,
        deadline,
        writable: slot.pane.writable,
        output_end: None,
    });
    (slot.wake)();
    match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(reply) => reply,
        Err(_) => {
            let claimed = slot.pending.lock().unwrap().take().is_none();
            if writing && claimed {
                // A GUI that has already claimed the job may have written it.
                Reply::Unconfirmed
            } else {
                Reply::Busy
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::Key;

    #[test]
    fn native_tab_uses_a_live_writable_owner_and_a_distinct_receipt() {
        let id = "a".repeat(32);
        let slot = Arc::new(Slot {
            pane: Pane {
                id: id.clone(),
                app: App::Forge,
                label: String::new(),
                pid: 1,
                number: 1,
                writable: false,
            },
            view: Arc::default(),
            pending: Mutex::new(None),
            wake: Box::new(|| panic!("read-only owners must not be woken")),
        });
        let directory = Mutex::new(vec![Arc::downgrade(&slot)]);
        let request = || Request::Open {
            target: wire::OpenTarget::Tab { pane: id.clone() },
            start: wire::Start::Shell,
        };
        assert!(matches!(dispatch(&directory, Request::open_catalog(), 1),
            Reply::Workspace { panes, windows, tabs, chords } if panes.len()==1 && windows.is_empty() && tabs.is_empty() && chords.is_empty()));
        assert!(matches!(
            dispatch(&directory, Request::List, 1),
            Reply::Catalog { .. }
        ));
        assert!(matches!(
            dispatch(&directory, request(), 1),
            Reply::ReadOnly
        ));
        assert!(matches!(
            dispatch(
                &directory,
                Request::Open {
                    target: wire::OpenTarget::Window { app: App::Forge },
                    start: wire::Start::Shell
                },
                1
            ),
            Reply::Invalid
        ));
        drop(slot);
        assert!(matches!(dispatch(&directory, request(), 1), Reply::Gone));
        for (writable, expired) in [(true, true), (true, false), (false, false)] {
            let (reply, result) = mpsc::sync_channel(1);
            let mut deadline = Instant::now();
            if !expired {
                deadline += Duration::from_secs(1);
            }
            let job = Job {
                epoch: 0,
                request: request(),
                view: Arc::default(),
                reply,
                deadline,
                writable,
                output_end: None,
            };
            job.open_tab(|_, _| panic!("inactive request must expire without opening"));
            let observed = result.try_recv().unwrap();
            assert!(match (writable, expired) {
                (false, _) => matches!(observed, Reply::ReadOnly),
                (true, true) => matches!(observed, Reply::Busy),
                _ => matches!(observed, Reply::Gone),
            });
        }
    }

    #[test]
    fn only_a_claimed_write_can_have_an_uncertain_receipt() {
        let id = "a".repeat(32);
        let slot: Arc<Slot> = Arc::new_cyclic(|weak: &Weak<Slot>| {
            let weak = weak.clone();
            let published = AtomicU64::new(0);
            Slot {
                pane: Pane {
                    id: id.clone(),
                    app: App::Frost,
                    label: String::new(),
                    pid: 1,
                    number: 1,
                    writable: true,
                },
                view: Arc::default(),
                pending: Mutex::new(None),
                wake: Box::new(move || {
                    // Drop the response channel after claiming the job.
                    let portal = Portal(weak.upgrade());
                    if let Some(read) = portal.take_read() {
                        assert!(matches!(
                            read.request,
                            Request::Read { .. } | Request::History { .. }
                        ));
                    } else {
                        let mut resume = None;
                        let claim =
                            |n, at: &mut Option<u64>| portal.take_after_output(&published, n, at);
                        if published.load(Ordering::Acquire) == 0 {
                            // No published output. Claim the first write now,
                            // even if the PTY worker might publish next.
                            assert!(claim(0, &mut resume).unwrap().is_write());
                            assert_eq!(resume, None);
                            published.store(4, Ordering::Release);
                            return;
                        }
                        // The next write must stay cancellable. Further PTY
                        // publications cannot move the goal or run it twice.
                        assert!(claim(2, &mut resume).is_none());
                        assert_eq!(resume, Some(4));
                        published.store(10, Ordering::Release);
                        assert!(claim(3, &mut resume).is_none());
                        assert_eq!(resume, Some(4));
                        assert!(portal.take_read().is_none());
                        let job = claim(4, &mut resume).unwrap();
                        assert!(job.is_write());
                        assert_eq!(resume, None);
                        assert!(claim(10, &mut resume).is_none());
                    }
                }),
            }
        });
        let directory = Mutex::new(vec![Arc::downgrade(&slot)]);
        let read = Request::Read {
            pane: id.clone(),
            known: String::new(),
            pages: false,
            codex: false,
        };
        let write = || Request::Write {
            pane: id.clone(),
            generation: 1,
            input: Input::Key { key: Key::Enter },
        };
        assert!(matches!(dispatch(&directory, read, 1), Reply::Busy));
        let history = Request::History {
            pane: id.clone(),
            generation: 1,
            cursor: "older".into(),
        };
        assert!(matches!(dispatch(&directory, history, 1), Reply::Busy));
        for _ in 0..2 {
            assert!(matches!(
                dispatch(&directory, write(), 1),
                Reply::Unconfirmed
            ));
        }
    }

    #[test]
    fn a_page_can_use_but_never_publish_or_upgrade_a_read_only_binding() {
        let view = Arc::new(Mutex::new(View::default()));
        let page = |epoch, local, writable, generation| {
            let (reply, result) = mpsc::sync_channel(1);
            let job = Job {
                epoch,
                view: view.clone(),
                request: Request::History {
                    pane: "a".repeat(32),
                    generation,
                    cursor: "older".into(),
                },
                reply,
                writable,
                deadline: Instant::now() + RESPONSE_LIMIT,
                output_end: None,
            };
            assert_eq!(job.history_cursor().as_deref(), Some("older"));
            assert!(!job.is_write());
            job.answer(local, true, |input| {
                assert!(input.is_none());
                Reply::History(wire::HistoryPage {
                    rows: vec![vec![]],
                    cols: 20,
                    clipped: false,
                    cursor: String::new(),
                })
            });
            result.recv().unwrap()
        };
        assert!(matches!(page(1, 7, false, 1), Reply::Gone));
        assert!(view.lock().unwrap().binding.is_none());
        let serial = view.lock().unwrap().publish(1, 7, false, false).unwrap();
        assert!(matches!(page(1, 7, false, serial), Reply::History(_)));
        assert!(matches!(page(3, 7, false, serial), Reply::Gone));
        assert!(matches!(page(1, 8, false, serial), Reply::Gone));
        assert!(matches!(page(1, 7, true, serial), Reply::Gone));
        assert!(!view.lock().unwrap().permits(1, 7, serial));
    }

    #[test]
    fn same_pane_reconnect_requires_a_fresh_frame_and_generation() {
        let view = Arc::new(Mutex::new(View::default()));
        let exchange = |epoch, generation, request| {
            let (reply, result) = mpsc::sync_channel(1);
            Job {
                epoch,
                view: view.clone(),
                request,
                reply,
                writable: true,
                deadline: Instant::now() + RESPONSE_LIMIT,
                output_end: None,
            }
            .answer(generation, true, |input| {
                if input.is_some() {
                    Reply::Accepted
                } else {
                    Reply::hosted(
                        &jterm_engine::terminal::Terminal::new(2, 20)
                            .unwrap()
                            .frame()
                            .unwrap(),
                    )
                }
            });
            result.recv().unwrap()
        };
        let read = |known| Request::Read {
            pane: "a".repeat(32),
            known,
            pages: false,
            codex: false,
        };
        let write = |generation| Request::Write {
            pane: "a".repeat(32),
            generation,
            input: Input::Key { key: Key::Enter },
        };
        assert!(matches!(exchange(1, 7, write(7)), Reply::Gone));
        let Reply::Frame { frame: first } = exchange(1, 7, read(String::new())) else {
            panic!()
        };
        assert!(matches!(
            exchange(1, 7, read(first.revision.clone())),
            Reply::Unchanged
        ));
        assert!(matches!(
            exchange(1, 7, write(first.generation)),
            Reply::Accepted
        ));
        assert!(matches!(
            exchange(3, 7, write(first.generation)),
            Reply::Gone
        ));
        let Reply::Frame { frame: next } = exchange(3, 7, read(first.revision)) else {
            panic!()
        };
        assert_ne!(first.generation, next.generation);
        assert!(matches!(
            exchange(3, 7, write(first.generation)),
            Reply::Gone
        ));
        assert!(matches!(
            exchange(3, 7, write(next.generation)),
            Reply::Accepted
        ));
        assert!(matches!(
            exchange(3, 8, write(next.generation)),
            Reply::Gone
        ));
    }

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
                epoch: 1,
                view: Arc::new(Mutex::new(View {
                    binding: Some((1, 7, true)),
                    serial: 7,
                    codex: None,
                    alternate: false,
                })),
                request: Request::Write {
                    pane: "a".repeat(32),
                    generation: 7,
                    input: Input::Key { key: Key::Enter },
                },
                reply,
                writable,
                output_end: None,
                deadline: Instant::now()
                    + if expired {
                        Duration::ZERO
                    } else {
                        RESPONSE_LIMIT
                    },
            };
            assert!(job.is_write());
            job.answer(generation, local, |_| panic!("unexpected write"));
            assert!(matches!(
                result.recv().unwrap(),
                Reply::Gone | Reply::Busy | Reply::ReadOnly
            ));
        }
    }
}
