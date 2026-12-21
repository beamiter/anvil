//! Match GtkTextView paragraph geometry to the local Codex cell grid.
//! Keep the text itself, GTK hit testing, selection and the PTY unchanged.
use super::gtk;
use gtk::{gdk, glib, pango, prelude::*};
use jterm_gtk_view::{EmbeddedTerminal, Pty};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Default)]
pub(crate) struct Grid {
    css: gtk::CssProvider,
    active: Cell<bool>,
    dirty: Cell<bool>,
    snapshot: RefCell<Option<Rc<glib::GString>>>,
    retries: Cell<u8>,
    fallback: RefCell<Option<gtk::TextTag>>,
    spacing: RefCell<BTreeMap<(bool, i32), gtk::TextTag>>,
    clock: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
}

impl Grid {
    pub(crate) fn attach<P: Pty>(
        terminal: &Rc<EmbeddedTerminal<P>>,
        space: &pango::Layout,
    ) -> Rc<Self> {
        let grid = Rc::new(Self::default());
        let view = terminal.pane().screen();
        let weak = Rc::downgrade(&grid);
        let owner = Rc::downgrade(terminal);
        let layout = space.clone();
        view.connect_map(move |view| {
            let (Some(grid), Some(clock)) = (weak.upgrade(), view.frame_clock()) else {
                return;
            };
            let weak = Rc::downgrade(&grid);
            let owner = owner.clone();
            let space = layout.clone();
            let handler = clock.connect_layout(move |_| {
                let Some(grid) = weak
                    .upgrade()
                    .filter(|g| g.active.get() && g.dirty.replace(false))
                else {
                    return;
                };
                if let Some(t) = owner.upgrade() {
                    grid.align(&t, &space);
                }
            });
            grid.clock.replace(Some((clock, handler)));
            grid.schedule();
        });
        let weak = Rc::downgrade(&grid);
        view.connect_unmap(move |_| {
            if let Some(grid) = weak.upgrade() {
                grid.disconnect();
            }
        });
        let weak = Rc::downgrade(&grid);
        view.buffer().connect_has_selection_notify(move |buffer| {
            if !buffer.has_selection() {
                if let Some(grid) = weak.upgrade() {
                    grid.schedule();
                }
            }
        });
        let weak = Rc::downgrade(&grid);
        view.buffer().connect_changed(move |_| {
            if let Some(grid) = weak.upgrade() {
                grid.snapshot.take();
                grid.schedule();
            }
        });
        grid
    }

    // A single immutable copy serves both divider layout and the matching
    // wheel paint. The first wheel can use the last completed layout directly.
    pub(super) fn text(&self, view: &gtk::TextView) -> Rc<glib::GString> {
        if let Some(text) = self.snapshot.borrow().as_ref() {
            return text.clone();
        }
        let text = Rc::new(super::painted(view));
        if self.active.get() && text.len() <= 512 * 1024 {
            self.snapshot.replace(Some(text.clone()));
        }
        text
    }

    fn disconnect(&self) {
        self.snapshot.take();
        self.dirty.set(false);
        if let Some((clock, id)) = self.clock.take() {
            clock.disconnect(id);
        }
    }

    fn schedule(&self) {
        self.retries.set(2);
        self.request_layout();
    }

    // A GTK buffer change may precede the end of a synchronized PTY update.
    // Give the matching frame a chance to arrive without polling while idle.
    fn retry(&self) {
        if let Some(left) = self.retries.get().checked_sub(1) {
            self.retries.set(left);
            self.request_layout();
        }
    }

    fn request_layout(&self) {
        if self.active.get() && !self.dirty.get() {
            if let Some((clock, _)) = self.clock.borrow().as_ref() {
                self.dirty.set(true);
                clock.request_phase(gdk::FrameClockPhase::LAYOUT);
            }
        }
    }

    #[allow(deprecated)]
    pub(crate) fn set_active(&self, view: &gtk::TextView, space: &pango::Layout, active: bool) {
        if self.active.replace(active) == active {
            return;
        }
        if active {
            self.refresh(view, space);
            view.style_context()
                .add_provider(&self.css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
        } else {
            self.snapshot.take();
            self.dirty.set(false);
            view.style_context().remove_provider(&self.css);
            self.clear(view);
        }
    }

    fn clear(&self, view: &gtk::TextView) {
        let table = view.buffer().tag_table();
        if let Some(tag) = self.fallback.take() {
            table.remove(&tag);
        }
        for (_, tag) in self.spacing.take() {
            table.remove(&tag);
        }
    }

    pub(crate) fn refresh(&self, view: &gtk::TextView, space: &pango::Layout) {
        if !self.active.get() {
            return;
        }
        self.clear(view);
        // Size from the configured terminal font, never from fallback glyphs.
        let height = (f64::from(space.size().1) / f64::from(pango::SCALE))
            .round()
            .max(1.);
        self.css
            .load_from_string(&format!("textview {{ line-height: {height}px; }}"));
        self.schedule();
    }

    fn align<P: Pty>(&self, terminal: &EmbeddedTerminal<P>, space: &pango::Layout) {
        let view = terminal.pane().screen();
        let buffer = view.buffer();
        if buffer.has_selection() || buffer.char_count() > 128 * 1024 || buffer.line_count() > 512 {
            return;
        }
        let painted = self.text(view);
        if !painted.contains('│') {
            if self.fallback.borrow().is_some() || !self.spacing.borrow().is_empty() {
                self.clear(view);
            }
            return;
        }
        let Some(frame) = terminal.inspect(|t| {
            if t.alternate_screen_active() && !t.publication_held() {
                t.frame().ok()
            } else {
                None
            }
        }) else {
            return self.retry();
        };
        if !crate::quick_select_dialog::Alternate::matches(&frame, &painted) {
            return self.retry();
        }
        let advance = f64::from(space.size().0) / f64::from(pango::SCALE);
        if advance < 1. {
            return;
        }
        // A printed scalar count cannot recover physical columns for emoji
        // sequences. Take the column from the VT frame and only use the GTK
        // character count to find its corresponding iterator.
        let mut rails = BTreeMap::<usize, usize>::new();
        for row in frame.rows() {
            for (x, c) in row.cells.iter().enumerate() {
                if c.character == '│' && !c.flags.wide_continuation() {
                    *rails.entry(x).or_default() += 1;
                }
            }
        }
        rails.retain(|x, rows| *x >= 4 && *rows >= 3);
        if rails.is_empty() || rails.len() > 8 {
            self.clear(view);
            return;
        }
        self.stabilize_rows(&buffer, &painted);
        // Resizing and changing titles create new gap widths throughout a
        // session. Reclaim tags that are no longer attached to any text.
        if self.spacing.borrow().len() >= 192 {
            let table = buffer.tag_table();
            let tags = std::mem::take(&mut *self.spacing.borrow_mut());
            for (key, tag) in tags {
                let mut it = buffer.start_iter();
                if it.has_tag(&tag) || it.forward_to_tag_toggle(Some(&tag)) {
                    self.spacing.borrow_mut().insert(key, tag);
                } else {
                    table.remove(&tag);
                }
            }
        }
        // Nothing to the right of the last divider can affect its position.
        // A right-hand preview may contain hundreds of annotated cells.
        let last = *rails.last_key_value().expect("nonempty divider set").0;
        let margin = view.left_margin();
        for (y, row) in frame.rows().iter().enumerate() {
            let mut offset = 0;
            let mut start = 0;
            let mut gap = 0;
            let line = y as i32;
            // Grapheme annotations are sparse and ordered by terminal column.
            // Advance once through them instead of looking up every cell.
            let mut clusters = frame.row_clusters(y).peekable();
            for (x, c) in row.cells.iter().enumerate() {
                if x > last {
                    break;
                }
                if c.flags.wide_continuation() {
                    continue;
                }
                if c.character == '│' && rails.contains_key(&x) {
                    let left = f64::from(margin) + x as f64 * advance;
                    let center = left + advance * 0.5;
                    self.fit(
                        view,
                        &buffer,
                        line,
                        if gap > 0 { offset - gap.min(8) } else { start },
                        offset,
                        (center, advance),
                    );
                    start = offset + 1;
                }
                let count = clusters
                    .next_if(|(col, _)| *col == x)
                    .map_or(1, |(_, s)| s.chars().count() as i32);
                gap = if c.character == ' ' && count == 1 {
                    gap + 1
                } else {
                    0
                };
                offset += count;
            }
        }
    }

    // CSS sets an absolute height on each Pango run, but GTK combines
    // the largest ascent and descent from *different* runs. A CJK line can
    // therefore be a pixel taller and move the composer on each wheel step.
    // Let the separator set the baseline. Limit the other runs' contribution
    // to line metrics without changing glyph size, width or buffer contents.
    fn stabilize_rows(&self, buffer: &gtk::TextBuffer, painted: &str) {
        let existing = self.fallback.borrow().clone();
        let tag = if let Some(tag) = existing {
            tag
        } else {
            let tag = gtk::TextTag::builder().line_height(0.65).build();
            if !buffer.tag_table().add(&tag) {
                return;
            }
            self.fallback.replace(Some(tag.clone()));
            tag
        };
        // Leave ASCII shaping and cursor geometry untouched. Work in GTK
        // character offsets and tag contiguous fallback runs in one call.
        let mut offset = 0;
        for text in painted.split('\n') {
            let mut start = None;
            let has_divider = text.contains('│');
            for ch in text.chars().chain(std::iter::once('\n')) {
                if has_divider && !ch.is_ascii() && ch != '│' {
                    start.get_or_insert(offset);
                } else if let Some(left) = start.take() {
                    let from = buffer.iter_at_offset(left);
                    let to = buffer.iter_at_offset(offset);
                    let mut next = from;
                    if !from.has_tag(&tag) || (next.forward_to_tag_toggle(Some(&tag)) && next < to)
                    {
                        buffer.apply_tag(&tag, &from, &to);
                    }
                }
                offset += 1;
            }
        }
    }

    fn fit(
        &self,
        view: &gtk::TextView,
        buffer: &gtk::TextBuffer,
        line: i32,
        start: i32,
        end: i32,
        (center, advance): (f64, f64),
    ) {
        if start >= end {
            return;
        }
        // GtkTextTag spacing is unsigned in effect. For a too-wide
        // fallback glyph, narrow only empty padding, then make up the
        // remaining distance with positive spacing. Never shrink ink.
        for _ in 0..4 {
            let Some(iter) = buffer.iter_at_line_offset(line, end) else {
                return;
            };
            if iter.char() != '│' {
                return;
            }
            // Snap the stroke center, not just the character origin.
            // GTK rounds the character rectangle and truncates the caret.
            // Sampling both edges gives quarter-pixel precision, enough to
            // keep the darkest pixel in the same column across fallback runs.
            let mut next = iter;
            next.forward_char();
            let edge = |it: &gtk::TextIter| {
                let x = view.iter_location(it).x();
                let caret = view.cursor_locations(Some(it)).0.x();
                f64::from(x + caret) * 0.5 + 0.25
            };
            let delta = if (advance - advance.round()).abs() < 0.0625 {
                (center - advance * 0.5).round() - f64::from(view.iter_location(&iter).x())
            } else {
                center.floor() + 0.5 - (edge(&iter) + edge(&next)) * 0.5
            };
            if delta == 0. || delta.abs() > 256. {
                return;
            }
            let Some(from) = buffer.iter_at_line_offset(line, start) else {
                return;
            };
            let previous = from.tags().into_iter().find_map(|tag| {
                self.spacing
                    .borrow()
                    .iter()
                    .find_map(|(&key, value)| (value == &tag).then_some((key, tag.clone())))
            });
            let (mut compact, old) = previous.as_ref().map_or((false, 0), |p| p.0);
            let mut spacing =
                old + (delta * f64::from(pango::SCALE) / f64::from(end - start)).round() as i32;
            if spacing < 0 {
                if compact || !buffer.text(&from, &iter, true).bytes().all(|b| b == b' ') {
                    return;
                }
                compact = true;
                spacing = 0;
            }
            if spacing > 128 * pango::SCALE {
                return;
            }
            let key = (compact, spacing);
            let existing = self.spacing.borrow().get(&key).cloned();
            let tag = if let Some(existing) = existing {
                existing
            } else {
                if self.spacing.borrow().len() >= 1024 {
                    return;
                }
                let builder = gtk::TextTag::builder().letter_spacing(spacing);
                let tag = if compact {
                    // A fixed CSS line height on a smaller font adds extra
                    // descent. Keep the padding within the normal baseline.
                    builder.scale(0.5).line_height(1.0).build()
                } else {
                    builder.build()
                };
                if !buffer.tag_table().add(&tag) {
                    return;
                }
                self.spacing.borrow_mut().insert(key, tag.clone());
                tag
            };
            if let Some((_, old)) = previous {
                buffer.remove_tag(&old, &from, &iter);
            }
            // Tag notifications may reenter the host. Reacquire both
            // iterators rather than carrying them across callbacks.
            let Some(from) = buffer.iter_at_line_offset(line, start) else {
                return;
            };
            let Some(to) = buffer.iter_at_line_offset(line, end) else {
                return;
            };
            if to.char() != '│' {
                return;
            }
            buffer.apply_tag(&tag, &from, &to);
        }
    }
}

impl Drop for Grid {
    fn drop(&mut self) {
        self.disconnect();
    }
}
