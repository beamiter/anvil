//! A single admitted PTY read can pause at a command-completing prompt.
//! The native actor retains every subsequent read until this callback finishes.

use super::{
    coalesce_bytes_events, replay_finished_output, BlockCardPreparation, CompletionProvenance,
    OwnedPty, ParserEvent, PendingPromptFinalize, ReaderCtx, ReplayedOutput, ResetAwareParserPart,
    ShellMarkerPosition,
};
use relm4::gtk::{gio, glib};
use std::{io, rc::Rc, time::Instant};
use tokio::sync::{Semaphore, SemaphorePermit};

static PREPARATION_SLOTS: Semaphore = Semaphore::const_new(2);

struct ReadCursor {
    /// Do not parse later parts up front. ED3/RIS, opaque strings and APC
    /// depend on effects dispatched from the earlier parts of this same read.
    parts: std::vec::IntoIter<ResetAwareParserPart>,
    events: Vec<ParserEvent>,
    positions: std::vec::IntoIter<Option<ShellMarkerPosition>>,
    index: usize,
}

impl ReadCursor {
    fn new(reader: &ReaderCtx) -> Self {
        Self {
            parts: Vec::new().into_iter(),
            events: reader.event_buf.take(),
            positions: Vec::new().into_iter(),
            index: 0,
        }
    }

    fn fill(&mut self, reader: &ReaderCtx, bytes: &[u8]) {
        reader.observe_capability_bytes(bytes);
        self.events.clear();
        let mut positions = Vec::new();
        reader.parser.borrow_mut().feed_with_marker_positions(
            bytes,
            &mut self.events,
            &mut positions,
        );
        self.positions = positions.into_iter();
        self.index = 0;
        coalesce_bytes_events(&mut self.events);
    }

    fn next_part(&mut self, reader: &ReaderCtx) -> bool {
        for part in self.parts.by_ref() {
            if let Some(bytes) = reader.parser_part_bytes(part) {
                self.fill(reader, &bytes);
                return true;
            }
        }
        false
    }

    fn next(&mut self) -> Option<(&ParserEvent, Option<ShellMarkerPosition>)> {
        let event = self.events.get(self.index)?;
        self.index += 1;
        let position = if event.is_shell_lifecycle() {
            self.positions.next().flatten()
        } else {
            None
        };
        Some((event, position))
    }
}

pub(super) struct PendingOrderedRead {
    completion: PendingPromptFinalize,
    cursor: ReadCursor,
}

pub(super) struct OrderedReader {
    owner: Rc<ReaderCtx>,
    source: glib::JoinHandle<()>,
}

impl OrderedReader {
    pub(super) fn install(
        owner: Rc<ReaderCtx>,
        pty: &OwnedPty,
        first_pty_output: Rc<jterm_core::pty_reader::FirstPtyOutput>,
    ) -> io::Result<Self> {
        let output_owner = Rc::downgrade(&owner);
        let exit_owner = output_owner.clone();
        let source = pty.start_ordered_reader(
            move |data, read_at| {
                let owner = output_owner.clone();
                let first_pty_output = first_pty_output.clone();
                async move {
                    if let Some(owner) = owner.upgrade() {
                        if !data.is_empty() {
                            first_pty_output.observe(&data);
                            owner.process_ordered_read(&data, read_at).await;
                        }
                    }
                }
            },
            move |status| {
                if let Some(owner) = exit_owner.upgrade() {
                    owner.handle_reader_exit(status);
                }
            },
        )?;
        Ok(Self { owner, source })
    }

    pub(super) fn finish_before_close(&self) {
        self.owner.closing.set(true);
        if self.owner.pending_ordered_read.borrow().is_some() {
            // Temporarily disarm release before resetting the live selection.
            self.owner.selection_feed_hold.discard_on_close();
            self.owner.finish_pending_ordered_read();
        }
    }

    pub(super) fn cancel(&self) {
        self.source.abort();
        self.owner.closing.set(true);
        self.owner.pending_ordered_read.take();
        self.owner.selection_feed_hold.discard_on_close();
    }
}

impl ReaderCtx {
    async fn process_ordered_read(self: &Rc<Self>, data: &[u8], read_at: Option<Instant>) {
        let origin = read_at.and_then(|at| self.watch_reader.fresh_origin(at));
        if self.selection_feed_hold.try_buffer(data) {
            return;
        }
        self.watch_reader.begin_dispatch(origin, Instant::now());
        let mut cursor = ReadCursor::new(self);
        cursor.events.clear();
        let borrowed_passthrough = self.reset_splitter.borrow().can_forward_borrowed(data);
        if borrowed_passthrough {
            cursor.fill(self, data);
        } else {
            cursor.parts = self.reset_splitter.borrow_mut().feed(data).into_iter();
        }

        loop {
            while let Some((event, position)) = cursor.next() {
                if !matches!(event, ParserEvent::PromptStart) {
                    self.handle_event(event, position);
                    continue;
                }
                let Some(completion) = self.prepare_prompt_start(position) else {
                    continue;
                };
                if !self.can_prepare_card(&completion) {
                    self.commit_prompt_start(completion);
                    continue;
                }
                self.pending_ordered_read
                    .replace(Some(PendingOrderedRead { completion, cursor }));
                let slot = PREPARATION_SLOTS
                    .acquire()
                    .await
                    .expect("the card preparation semaphore is never closed");
                let worker = {
                    let pending = self.pending_ordered_read.borrow();
                    let Some(pending) = pending.as_ref() else {
                        // Closing drained the accepted read while we queued.
                        return;
                    };
                    self.start_card_preparation(&pending.completion, slot)
                };
                let prepared = worker.await;
                let Some(pending) = self.pending_ordered_read.take() else {
                    // Closing finished all remaining effects of this accepted read.
                    return;
                };
                if let Ok(prepared) = prepared {
                    pending.completion.payload.prepared.replace(Some(prepared));
                }
                if self.selection_feed_hold.is_holding() {
                    self.pending_ordered_read.replace(Some(pending));
                    let owner = Rc::downgrade(self);
                    self.selection_feed_hold.park_parsed_prefix(move || {
                        if let Some(owner) = owner.upgrade() {
                            owner.finish_pending_ordered_read();
                        }
                    });
                    return;
                }
                self.commit_prompt_start(pending.completion);
                cursor = pending.cursor;
            }
            if !cursor.next_part(self) {
                break;
            }
        }
        self.finish_read_watch_dispatch(cursor);
    }

    fn can_prepare_card(&self, completion: &PendingPromptFinalize) -> bool {
        const MIN_CAPTURE: usize = 512 * 1024;
        !self.closing.get()
            && !completion.record.is_background
            && completion.record.completion_provenance == CompletionProvenance::ShellReported
            && completion.shell_is_foreground
            && self.active_agent_execution_rc.get().is_none()
            && self.live_raw_output_rc.borrow().len() >= MIN_CAPTURE
    }

    fn start_card_preparation(
        &self,
        completion: &PendingPromptFinalize,
        slot: SemaphorePermit<'static>,
    ) -> gio::JoinHandle<(ReplayedOutput, BlockCardPreparation)> {
        // The captured bytes stay in their existing owner while a pane waits.
        let output = self
            .live_raw_output_rc
            .borrow_mut()
            .make_contiguous()
            .to_vec();
        let capture_size = completion.payload.pty_winsize;
        let dropped_front = completion.payload.dropped_front;
        let cols = super::bounded_finished_vte_columns(self.backend.grid_cols());
        gio::spawn_blocking(move || {
            let _slot = slot;
            let replayed = replay_finished_output(&output, dropped_front, capture_size);
            let card = BlockCardPreparation::new(&replayed, capture_size, cols);
            (replayed, card)
        })
    }

    fn finish_pending_ordered_read(&self) {
        let Some(pending) = self.pending_ordered_read.take() else {
            return;
        };
        self.commit_prompt_start(pending.completion);
        let mut cursor = pending.cursor;
        loop {
            while let Some((event, position)) = cursor.next() {
                self.handle_event(event, position);
            }
            if !cursor.next_part(self) {
                break;
            }
        }
        self.finish_read_watch_dispatch(cursor);
    }

    fn finish_read_watch_dispatch(&self, mut cursor: ReadCursor) {
        cursor.events.clear();
        self.event_buf.replace(cursor.events);
        if let Some(resize) = &self.pty_winsize.inline_resize {
            resize.note_output();
        }
        self.watch_reader.end_dispatch(Instant::now());
    }
}
