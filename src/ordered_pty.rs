//! GTK delivery for the prepared runtime actor on the published Core pin.

use futures_channel::mpsc::{self, Receiver};
use futures_util::future::{AbortHandle, Abortable};
use futures_util::StreamExt;
use jterm_runtime::child_lifecycle::{ChildLifecycle, EscalationPolicy};
use jterm_runtime::exit_status::{ExitTail, PtyExit};
use jterm_runtime::pty_session::PreparedPty;
use jterm_runtime::runtime_wake::WakeSink;
use jterm_runtime::session_actor::WriteError;
use jterm_runtime::session_actor::{SessionEvent, SplitWriteLimits};
use relm4::gtk::glib;
use std::future::{ready, Future};
use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const REPLY_BYTES: usize = 64 * 1024;
const REPLY_ENTRIES: usize = 16;

/// Presents a prepared native PTY to a GTK main-context consumer. The actor
/// owns all I/O, and the view can attach exactly one output consumer.
pub(crate) struct PreparedPtySession {
    actor: Arc<Mutex<Option<Arc<PreparedPty>>>>,
    wakeups: Mutex<Option<Receiver<()>>>,
    attachment_abort: Mutex<Option<AbortHandle>>,
    wake: WakeSink,
}

impl PreparedPtySession {
    pub fn start(
        master: OwnedFd,
        child: Arc<ChildLifecycle>,
        policy: EscalationPolicy,
        poll_reap: impl Fn(&ChildLifecycle) -> Option<i32> + Send + 'static,
        user_bytes: usize,
        user_entries: usize,
    ) -> io::Result<Self> {
        // One producer always has one reserved slot. The source holds the
        // actual events, so additional wake signals can safely coalesce.
        let (sender, wakeups) = mpsc::channel(0);
        let sender = Mutex::new(sender);
        let wake = WakeSink::new(move || {
            if let Ok(mut sender) = sender.lock() {
                let _ = sender.try_send(());
            }
        });
        let actor = PreparedPty::start(
            master,
            child,
            policy,
            poll_reap,
            SplitWriteLimits {
                user_bytes,
                response_bytes: REPLY_BYTES,
                entries: user_entries.saturating_add(REPLY_ENTRIES),
                coalesce_bytes: 4096,
            },
            REPLY_ENTRIES,
            wake.clone(),
        )?;
        Ok(Self {
            actor: Arc::new(Mutex::new(Some(Arc::new(actor)))),
            wakeups: Mutex::new(Some(wakeups)),
            attachment_abort: Mutex::new(None),
            wake,
        })
    }

    fn actor(&self) -> Option<Arc<PreparedPty>> {
        self.actor.lock().ok()?.clone()
    }

    pub fn write_input(&self, bytes: Vec<u8>) -> Result<(), WriteError> {
        self.actor().ok_or(WriteError::Closed)?.write_input(bytes)
    }

    pub fn write_reply(&self, bytes: &[u8]) -> Result<(), WriteError> {
        self.actor()
            .ok_or(WriteError::Closed)?
            .write_reply(bytes.to_vec())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.actor()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .resize(cols, rows)
    }

    pub fn inspect_fd<R>(&self, inspect: impl FnOnce(RawFd) -> R) -> Option<R> {
        self.actor()?.inspect_fd(inspect)
    }

    pub fn foreground_is_codex(&self) -> bool {
        self.actor()
            .is_some_and(|actor| actor.foreground_is_codex())
    }

    pub fn input_stamp(&self) -> Option<u64> {
        self.actor()?.input_stamp()
    }

    pub fn try_write_control(&self, byte: u8, validate: impl FnOnce(i32) -> bool) -> bool {
        self.actor()
            .is_some_and(|actor| actor.try_write_control(byte, validate))
    }

    pub fn attach(
        &self,
        mut output: impl FnMut(Vec<u8>, Option<Instant>) + 'static,
        exited: impl FnOnce(PtyExit) + 'static,
    ) -> io::Result<()> {
        self.attach_ordered(
            move |bytes, at| {
                output(bytes, at);
                ready(())
            },
            exited,
        )
        .map(|_| ())
    }

    /// Allow one GTK consumer to yield during a batch. Subsequent output and
    /// EOF remain on the bounded PTY actor queue until that batch completes.
    ///
    /// The callback runs on the owning thread of the default GTK main context.
    /// `stop()` cancels a suspended callback and discards pending delivery.
    /// A callback already executing can finish. Dropping the returned handle
    /// leaves delivery running. Aborting it stops delivery, while PTY
    /// ownership remains with the session until it is stopped or dropped.
    pub fn attach_ordered<F>(
        &self,
        mut output: impl FnMut(Vec<u8>, Option<Instant>) -> F + 'static,
        exited: impl FnOnce(PtyExit) + 'static,
    ) -> io::Result<glib::JoinHandle<()>>
    where
        F: Future<Output = ()> + 'static,
    {
        // Serialize registration with stop(), which releases the actor lock
        // before cancelling delivery.
        let mut attachment_abort = self
            .attachment_abort
            .lock()
            .map_err(|_| io::Error::other("PTY output attachment is unavailable"))?;
        if self.actor().is_none() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let actor = Arc::downgrade(&self.actor);
        let mut wakeups = self
            .wakeups
            .lock()
            .map_err(|_| io::Error::other("PTY output receiver is unavailable"))?
            .take()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::AlreadyExists, "PTY output already attached")
            })?;
        let (abort, registration) = AbortHandle::new_pair();
        *attachment_abort = Some(abort);
        drop(attachment_abort);

        let deliver = async move {
            let mut tail = ExitTail::Complete;
            while wakeups.next().await.is_some() {
                loop {
                    let Some(slot) = actor.upgrade() else {
                        return;
                    };
                    let Some(owner) = slot.lock().ok().and_then(|actor| actor.clone()) else {
                        return;
                    };
                    let completion = match owner.next_event() {
                        Some(SessionEvent::Exit(code)) => {
                            // Stop and natural exit each take the same actor slot.
                            if slot
                                .lock()
                                .ok()
                                .and_then(|mut actor| actor.take())
                                .is_none()
                            {
                                return;
                            }
                            owner.freeze_after_exit();
                            drop(owner);
                            exited(PtyExit { code, tail });
                            return;
                        }
                        Some(SessionEvent::Output(batch)) => {
                            let read_at = batch
                                .fragments()
                                .find_map(|part| part.origin.map(|origin| origin.read_at));
                            Some(output(batch.into_bytes(), read_at))
                        }
                        Some(SessionEvent::ExitTail(status)) => {
                            tail = status;
                            None
                        }
                        Some(SessionEvent::Error(error)) => {
                            glib::g_warning!("jterm-runtime", "{error}");
                            None
                        }
                        None => break,
                    };
                    drop(owner);
                    if let Some(completion) = completion {
                        completion.await;
                    }
                    // Long output bursts yield to GTK input and repaint.
                    glib::timeout_future_with_priority(
                        glib::Priority::DEFAULT_IDLE,
                        Duration::ZERO,
                    )
                    .await;
                }
            }
        };
        let dispatch = glib::MainContext::default().spawn_local_with_priority(
            glib::Priority::DEFAULT_IDLE,
            async move {
                let _ = Abortable::new(deliver, registration).await;
            },
        );
        Ok(dispatch)
    }

    pub fn stop(&self) {
        let actor = self.actor.lock().ok().and_then(|mut actor| actor.take());
        if let Some(abort) = self
            .attachment_abort
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
        {
            abort.abort();
        }
        if let Some(actor) = actor {
            actor.stop();
            drop(actor);
            self.wake.wake();
        }
    }
}

impl Drop for PreparedPtySession {
    fn drop(&mut self) {
        self.stop();
    }
}
