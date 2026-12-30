// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! GTK runs input and embedded frame reads on the main context. A retained
//! runtime contributes an observer only while the phone is actually reading.
use crate::remote_gtk::{glib, prelude::*, TextView};
use crate::terminal_remote::{
    connection,
    wire::{Run, CARD_BYTES, CARD_RUNS, HISTORY, MAX_ROWS},
    App, Job, Portal, Reply,
};
use jterm_gtk_view::{EmbeddedTerminal, Pty, RuntimeObserver, TerminalPane};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

type Pump = Rc<dyn Fn()>;
thread_local! {
    static PUMPS: RefCell<BTreeMap<u64, Pump>> = const { RefCell::new(BTreeMap::new()) };
}

fn bind(app: App, screen: &TextView, handle: impl Fn(Job) + 'static) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let portal = Portal::new(app, move || {
        glib::idle_add_once(move || {
            // Clone before calling into GTK. Synchronous teardown may remove
            // this very entry, or install a new pane with a different id.
            let pump = PUMPS.with(|all| all.borrow().get(&id).cloned());
            if let Some(pump) = pump {
                pump();
            }
        });
    });
    PUMPS.with(|all| {
        all.borrow_mut().insert(
            id,
            Rc::new(move || {
                if let Some(job) = portal.take() {
                    handle(job);
                }
            }),
        );
    });
    screen.connect_destroy(move |_| {
        PUMPS.with(|all| all.borrow_mut().remove(&id));
    });
}

// Block and Chat reset the grid when they move a command to a card.
// Keep only a small, already masked tail from the current local connection.
// Neither the shell command metadata nor persisted/restored cards are read.
struct Card {
    visible: Box<dyn Fn() -> bool>,
    rows: VecDeque<Vec<Run>>,
    clipped: bool,
}

#[derive(Default)]
pub(crate) struct Recent {
    epoch: Cell<Option<u64>>,
    cards: RefCell<VecDeque<Card>>,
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
        let Some(Reply::Frame { frame }) = terminal.inspect(|t| {
            if t.publication_held() || t.alternate_screen_active() {
                return None;
            }
            Some(Reply::hosted_with_history(&t.frame().ok()?, Some(t)))
        }) else {
            return;
        };
        let clipped = frame.clipped;
        let rows = frame.into_card_rows();
        if rows.is_empty() {
            return;
        }
        let mut cards = self.cards.borrow_mut();
        cards.push_back(Card {
            visible: Box::new(visible),
            rows: rows.into(),
            clipped,
        });
        let (mut lines, mut bytes, mut runs) = (0, 0, 0);
        for card in cards.iter_mut().rev() {
            let count = card
                .rows
                .iter()
                .rev()
                .take_while(|row| {
                    lines += 1;
                    bytes += row.iter().map(|run| run.0.len()).sum::<usize>();
                    runs += row.len();
                    lines <= HISTORY && bytes <= CARD_BYTES && runs <= CARD_RUNS
                })
                .count();
            card.clipped |= count < card.rows.len();
            card.rows.drain(..card.rows.len() - count);
        }
        cards.retain(|card| !card.rows.is_empty());
    }

    fn prepend(&self, mut reply: Reply) -> Reply {
        if let Reply::Frame { frame } = &mut reply {
            if frame.alternate || !self.current() {
                return reply;
            }
            let limit = MAX_ROWS
                .saturating_sub(frame.rows.len())
                .min(HISTORY.saturating_sub(frame.history));
            let cards = self.cards.borrow();
            let mut rows = Vec::new();
            for card in cards.iter().rev() {
                let remaining = limit - rows.len();
                if remaining == 0 {
                    break;
                }
                if (card.visible)() {
                    frame.clipped |= card.clipped || card.rows.len() > remaining;
                    rows.extend(card.rows.iter().rev().take(remaining).cloned());
                }
            }
            frame.history += rows.len();
            rows.reverse();
            frame.rows.splice(0..0, rows);
        }
        reply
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
        job.answer(1, pane.view_is_attached(), |input| {
            if let Some(input) = input {
                let bytes = terminal.inspect(|t| {
                    input.encode(|name, shift, ctrl| t.encode_key(name, shift, false, ctrl).ok())
                });
                return Reply::admitted(bytes.is_some_and(|bytes| pane.write_input(bytes).is_ok()));
            }
            terminal.inspect(|t| {
                if t.publication_held() {
                    return Reply::Busy;
                }
                let Ok(frame) = t.frame() else {
                    return Reply::Busy;
                };
                tail.prepend(Reply::hosted_with_history(&frame, Some(t)))
            })
        });
    });
    recent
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
        job.answer(
            owner.generation,
            pane.view_is_attached() && runtime.child_pid().is_some(),
            |input| {
                if let Some(input) = input {
                    let Some(bytes) = input.native_bytes(false, false, 0) else {
                        return Reply::Invalid;
                    };
                    return Reply::admitted(pane.write_input_for_attachment(&owner, bytes).is_ok());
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
                    .and_then(RuntimeObserver::latest)
                    .map_or(Reply::Busy, |publication| Reply::hosted(&publication.frame))
            },
        );
    });
}
