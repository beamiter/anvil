// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! GTK runs input and embedded frame reads on the main context. A retained
//! runtime contributes an observer only while the phone is actually reading.
use crate::remote_gtk::{glib, prelude::*, TextView, Widget};
use crate::terminal_remote::{connection, App, Job, Portal, Reply};
#[path = "cards.rs"]
mod cards;
use cards::Cards;
use jterm_engine::terminal::HistoryPage as PhysicalPage;
use jterm_gtk_view::{
    Attachment, EmbeddedTerminal, ObserverFrame, Pty, RuntimeObserver, RuntimeShell, TerminalPane,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Pump = Rc<dyn Fn()>;

struct Binding {
    pump: Pump,
    screen: glib::WeakRef<TextView>,
    pane: String,
}

thread_local! {
    static PUMPS: RefCell<BTreeMap<u64, Binding>> = const { RefCell::new(BTreeMap::new()) };
    static WAKE_TAB: RefCell<Option<Pump>> = const { RefCell::new(None) };
    static PENDING_TAB: RefCell<Option<Job>> = const { RefCell::new(None) };
}

// GTK owns one toplevel terminal window per process. Let both Relm4 and
// direct GTK updates recheck the original child after the main-loop handoff.
pub(crate) fn install_tabs(wake: impl Fn() + 'static) {
    WAKE_TAB.with(|current| *current.borrow_mut() = Some(Rc::new(wake)));
}

pub(crate) fn take_tab() -> Option<Job> {
    PENDING_TAB.with(|current| current.borrow_mut().take())
}

fn wake_tab(job: Job) {
    if let Some(wake) = WAKE_TAB.with(|current| current.borrow().clone()) {
        if let Some(old) = PENDING_TAB.with(|current| current.borrow_mut().replace(job)) {
            old.reject(Reply::Busy);
        }
        wake();
    } else {
        job.reject(Reply::Unavailable);
    }
}

/// Look up the live PTY under one terminal leaf, never the active page or
/// a guessed child number. Ambiguous widget trees do not name a destination.
pub(crate) fn pane_id(root: &Widget) -> Option<String> {
    PUMPS.with(|all| {
        let bindings = all.borrow();
        let mut matches = bindings.values().filter(|binding| {
            binding
                .screen
                .upgrade()
                .is_some_and(|screen| screen.is_ancestor(root))
        });
        let pane = matches.next()?.pane.clone();
        matches.next().is_none().then_some(pane)
    })
}

fn bind(app: App, screen: &TextView, handle: impl Fn(Job) + 'static) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let portal = Portal::new(app, move || {
        glib::idle_add_once(move || {
            // Clone before calling into GTK. Synchronous teardown may remove
            // this very entry, or install a new pane with a different id.
            let pump = PUMPS.with(|all| all.borrow().get(&id).map(|p| p.pump.clone()));
            if let Some(pump) = pump {
                pump();
            }
        });
    });
    let Some(pane) = portal.id().map(str::to_owned) else {
        return;
    };
    let binding = Binding {
        pane,
        screen: screen.downgrade(),
        pump: Rc::new(move || {
            if let Some(job) = portal.take() {
                if job.tab().is_some() {
                    wake_tab(job);
                } else {
                    handle(job);
                }
            }
        }),
    };
    PUMPS.with(|all| {
        all.borrow_mut().insert(id, binding);
    });
    screen.connect_destroy(move |_| {
        PUMPS.with(|all| all.borrow_mut().remove(&id));
    });
}

#[derive(Default)]
pub(crate) struct Recent {
    epoch: Cell<Option<u64>>,
    cards: RefCell<Cards>,
}

impl Recent {
    pub(crate) fn clear(&self) {
        self.cards.borrow_mut().clear();
    }

    fn current(&self) -> bool {
        let epoch = connection();
        if self.epoch.replace(epoch) != epoch {
            self.clear();
        }
        epoch.is_some()
    }

    pub(crate) fn capture<P: Pty>(
        &self,
        terminal: &EmbeddedTerminal<P>,
        visible: impl Fn() -> bool + 'static,
    ) {
        if !self.current() {
            return;
        }
        terminal.inspect(|t| self.cards.borrow_mut().capture(t, visible));
    }
}

pub(crate) fn embedded<P: Pty>(app: App, terminal: &Rc<EmbeddedTerminal<P>>) -> Rc<Recent> {
    let recent = Rc::new(Recent::default());
    let tail = recent.clone();
    let weak = Rc::downgrade(terminal);
    bind(app, terminal.pane().screen(), move |job| {
        let Some(terminal) = weak.upgrade() else {
            return job.reject(Reply::Gone);
        };
        let pane = terminal.pane();
        let history = job.history_cursor();
        let codex = job.wants_codex();
        let attached = pane.view_is_attached();
        job.answer(1, attached, |input| {
            if let Some(write) = input {
                if terminal.inspect(|t| t.publication_held()) {
                    return Reply::Busy;
                }
                if terminal.inspect(|t| t.alternate_screen_active()) != write.alternate {
                    return Reply::Gone;
                }
                let bytes = terminal.inspect(|t| {
                    write
                        .input
                        .hosted_bytes(t, || pane.pty().is_some_and(|p| p.foreground_is_codex()))
                });
                return Reply::admitted(bytes.is_some_and(|bytes| pane.write_input(bytes).is_ok()));
            }
            terminal.inspect(|t| {
                if t.publication_held() {
                    return Reply::Busy;
                }
                if let Some(cursor) = &history {
                    if !attached || !tail.current() {
                        return Reply::Gone;
                    }
                    return tail.cards.borrow().history(t, cursor);
                }
                let Ok(frame) = t.frame() else {
                    return Reply::Busy;
                };
                let mut reply = Reply::hosted_with_history(&frame, Some(t))
                    .for_hosted_codex(t, || {
                        codex && attached && pane.pty().is_some_and(|p| p.foreground_is_codex())
                    });
                if attached && tail.current() {
                    return tail.cards.borrow().prepend(reply);
                }
                if let Reply::Frame { frame } = &mut reply {
                    frame.history_cursor.clear();
                }
                reply
            })
        });
    });
    recent
}

// Allow an older pinned GTK dependency to compile unchanged. Its observer
// has no stable history coordinates, so it advertises only the live grid.
// The new inherent methods take precedence over these fallback methods.
#[allow(dead_code)]
trait LegacyObserver {
    fn latest_with_history(&self) -> Option<(Arc<ObserverFrame>, Range<u64>)>;
}
impl LegacyObserver for RuntimeObserver {
    fn latest_with_history(&self) -> Option<(Arc<ObserverFrame>, Range<u64>)> {
        self.latest().map(|frame| (frame, 0..0))
    }
}

#[allow(dead_code)]
trait LegacyShell {
    fn inspect_attached_codex<R>(
        &self,
        _: &Attachment,
        _: impl FnOnce(&jterm_engine::terminal::Terminal) -> R,
    ) -> Option<R> {
        None
    }

    fn attached_key_with_base(
        &self,
        _: &Attachment,
        name: &str,
        base: Option<char>,
        modifiers: jterm_engine::input::Modifiers,
    ) -> Option<Vec<u8>> {
        crate::terminal_remote::wire::Input::legacy_key(name, base, modifiers)
    }

    fn attached_codex_paste(
        &self,
        _: &Attachment,
    ) -> Option<jterm_engine::terminal::BracketedPasteFraming> {
        None
    }

    fn observed_history_page(
        &self,
        _: &Attachment,
        _: u64,
        _: usize,
    ) -> Result<Option<(u64, PhysicalPage)>, String> {
        Ok(None)
    }
}
impl LegacyShell for RuntimeShell {}

// Unmodified GTK pins can compare only the latest publication. The current
// pane checks and submits under the runtime lock instead.
#[allow(dead_code)]
trait LegacyPane {
    fn write_input_for_codex(
        &self,
        _: &Attachment,
        _: bool,
        _: impl FnOnce(&jterm_engine::terminal::Terminal) -> Option<Vec<u8>>,
    ) -> Result<bool, String> {
        Ok(false)
    }

    fn write_input_for_screen(
        &self,
        expected: &Attachment,
        alternate: bool,
        bytes: Vec<u8>,
    ) -> Result<bool, String>;
}
impl<P: Pty> LegacyPane for TerminalPane<P> {
    fn write_input_for_screen(
        &self,
        expected: &Attachment,
        alternate: bool,
        bytes: Vec<u8>,
    ) -> Result<bool, String> {
        let current = self
            .runtime()
            .ok_or("runtime unavailable")?
            .observe()?
            .latest()
            .ok_or("screen unavailable")?;
        if (current.frame.stamp().screen == jterm_engine::frame::Screen::Alternate) != alternate {
            return Ok(false);
        }
        self.write_input_for_attachment(expected, bytes)?;
        Ok(true)
    }
}

pub(crate) fn runtime<P: Pty>(app: App, pane: &Rc<TerminalPane<P>>) {
    if pane.runtime().is_none() {
        return;
    }
    let weak = Rc::downgrade(pane);
    let observer = Rc::new(RefCell::new(None::<RuntimeObserver>));
    let last_read = Rc::new(Cell::new(Instant::now()));
    bind(app, pane.screen(), move |job| {
        let Some(pane) = weak.upgrade() else {
            return job.reject(Reply::Gone);
        };
        let Some(runtime) = pane.runtime() else {
            return job.reject(Reply::Gone);
        };
        let Ok(owner) = pane.view_attachment() else {
            return job.reject(Reply::Gone);
        };
        let history = job.history_cursor();
        let codex = job.wants_codex();
        let attached = pane.view_is_attached();
        job.answer(
            owner.generation,
            attached && runtime.child_pid().is_some(),
            |input| {
                if let Some(write) = input {
                    if write.input.is_codex_action() {
                        return match pane.write_input_for_codex(&owner, write.alternate, |t| {
                            write.input.hosted_bytes(t, || true)
                        }) {
                            Ok(true) => Reply::Accepted,
                            Ok(false) => Reply::Gone,
                            Err(_) => Reply::Busy,
                        };
                    }
                    let Some(bytes) = write.input.encode(
                        |name, base, modifiers| {
                            runtime.attached_key_with_base(&owner, name, base, modifiers)
                        },
                        || runtime.attached_codex_paste(&owner),
                    ) else {
                        return Reply::Invalid;
                    };
                    return match pane.write_input_for_screen(&owner, write.alternate, bytes) {
                        Ok(true) => Reply::Accepted,
                        Ok(false) => Reply::Gone,
                        Err(_) => Reply::Busy,
                    };
                }
                if let Some(cursor) = &history {
                    if !attached {
                        return Reply::Gone;
                    }
                    return Reply::observed_history(cursor, |before, limit| {
                        runtime.observed_history_page(&owner, before, limit)
                    });
                }
                last_read.set(Instant::now());
                if observer.borrow().is_none() {
                    let Ok(view) = runtime.observe() else {
                        return Reply::Busy;
                    };
                    *observer.borrow_mut() = Some(view);
                    let weak = Rc::downgrade(&observer);
                    let last = last_read.clone();
                    glib::timeout_add_local(Duration::from_secs(4), move || {
                        let Some(observer) = weak.upgrade() else {
                            return glib::ControlFlow::Break;
                        };
                        if last.get().elapsed() >= Duration::from_secs(4) {
                            observer.borrow_mut().take();
                            return glib::ControlFlow::Break;
                        }
                        glib::ControlFlow::Continue
                    });
                }
                observer
                    .borrow()
                    .as_ref()
                    .and_then(|view| view.latest_with_history())
                    .map_or(Reply::Busy, |(publication, extent)| {
                        let live = codex && attached && !publication.closed;
                        let mut reply = live
                            .then(|| {
                                runtime.inspect_attached_codex(&owner, |t| {
                                    Reply::hosted(&publication.frame).for_hosted_codex(t, || true)
                                })
                            })
                            .flatten()
                            .unwrap_or_else(|| Reply::hosted(&publication.frame));
                        if let Reply::Frame { frame } = &mut reply {
                            if attached && !publication.closed {
                                frame.hosted_cursor(extent, publication.frame.reverse_video());
                            }
                        }
                        reply
                    })
            },
        );
    });
}
