//! Present terminal-provided shortcut hints without editing the live grid.
use super::{codex_hints, focused, foreground_codex, gtk};
use gtk::{glib, graphene, pango, prelude::*, subclass::prelude::*};
use jterm_gtk_view::{EmbeddedTerminal, Pty, TerminalPane};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

type Paint = dyn Fn(&HintOverlay, &gtk::Snapshot);

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct HintOverlay {
        pub(super) paint: RefCell<Option<Box<Paint>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HintOverlay {
        const NAME: &'static str = "JtermCodexHintOverlay";
        type Type = super::HintOverlay;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for HintOverlay {}

    impl WidgetImpl for HintOverlay {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(paint) = self.paint.borrow().as_ref() {
                paint(&self.obj(), snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct HintOverlay(ObjectSubclass<imp::HintOverlay>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

pub(super) fn install<P: Pty>(
    pane: &Rc<TerminalPane<P>>,
    pid: i32,
    embedded: Option<Weak<EmbeddedTerminal<P>>>,
) {
    let view = pane.screen();
    let Some(viewport) = view
        .ancestor(gtk::Overlay::static_type())
        .and_downcast::<gtk::Overlay>()
    else {
        return;
    };
    let hints: HintOverlay = glib::Object::new();
    hints.set_can_target(false);
    hints.set_focusable(false);
    hints.set_hexpand(true);
    hints.set_vexpand(true);
    hints.set_halign(gtk::Align::Fill);
    hints.set_valign(gtk::Align::Fill);
    viewport.add_overlay(&hints);
    viewport.set_measure_overlay(&hints, false);
    viewport.set_clip_overlay(&hints, true);
    let owner = Rc::downgrade(pane);
    hints
        .imp()
        .paint
        .replace(Some(Box::new(move |overlay, snapshot| {
            let Some(pane) = owner.upgrade().filter(|pane| focused(pane)) else {
                return;
            };
            let view = pane.screen();
            let buffer = view.buffer();
            let (cols, rows) = pane.grid_size();
            if buffer.line_count() != i32::from(rows) {
                return;
            }
            let additions = codex_hints::hints(usize::from(cols), usize::from(rows), |row| {
                line(&buffer, row).map_or_else(String::new, |(_, text)| {
                    let mut cells = String::with_capacity(text.len());
                    for ch in text.chars() {
                        let width = jterm_core::char_width::cached_char_width(ch);
                        if width > 0 {
                            cells.push(ch);
                            cells.extend(std::iter::repeat_n('�', width - 1));
                        }
                    }
                    cells
                })
            });
            // Ordinary shell output needs no process lookup or whole-grid copy.
            if additions.is_empty() || foreground_codex(pid).is_none() {
                return;
            }
            if let Some(embedded) = embedded.as_ref() {
                if !embedded
                    .upgrade()
                    .is_some_and(|terminal| terminal.inspect(|t| !t.publication_held()))
                {
                    return;
                }
            } else if pane.runtime().and_then(|owner| owner.child_pid()) != Some(pid) {
                return;
            }
            let font = buffer
                .start_iter()
                .tags()
                .into_iter()
                .filter(|tag| tag.is_family_set() || tag.is_size_set())
                .max_by_key(|tag| tag.priority())
                .and_then(|tag| tag.font_desc());
            let foreground = line(&buffer, usize::from(rows.saturating_sub(1)))
                .and_then(|(mut iter, text)| {
                    for _ in text.chars().take_while(|ch| ch.is_whitespace()) {
                        iter.forward_char();
                    }
                    iter.tags()
                        .into_iter()
                        .filter(|tag| tag.is_foreground_set())
                        .max_by_key(|tag| tag.priority())
                        .and_then(|tag| tag.foreground_rgba())
                })
                .unwrap_or_else(|| view.color());
            let space = view.create_pango_layout(Some(" "));
            space.set_font_description(font.as_ref());
            let advance = space.size().0 as f32 / pango::SCALE as f32;
            if advance < 1.0 {
                return;
            }
            snapshot.push_clip(&graphene::Rect::new(
                0.0,
                0.0,
                overlay.width() as f32,
                overlay.height() as f32,
            ));
            for hint in additions {
                let Some((mut iter, text)) = line(&buffer, hint.row) else {
                    continue;
                };
                let mut col = 0;
                for ch in text.chars() {
                    let width = jterm_core::char_width::cached_char_width(ch);
                    if col + width > hint.col {
                        break;
                    }
                    col += width;
                    iter.forward_char();
                    if col == hint.col {
                        break;
                    }
                }
                let rect = view.iter_location(&iter);
                let (x, y) =
                    view.buffer_to_window_coords(gtk::TextWindowType::Widget, rect.x(), rect.y());
                let Some(origin) =
                    view.compute_point(overlay, &graphene::Point::new(x as f32, y as f32))
                else {
                    continue;
                };
                let layout = view.create_pango_layout(Some(&hint.text));
                layout.set_font_description(font.as_ref());
                layout.set_single_paragraph_mode(true);
                let (_, height) = layout.pixel_size();
                let x = origin.x() + hint.col.saturating_sub(col) as f32 * advance;
                let y = origin.y() + (rect.height() - height).max(0) as f32 * 0.5;
                snapshot.save();
                snapshot.translate(&graphene::Point::new(x, y));
                snapshot.append_layout(&layout, &foreground);
                snapshot.restore();
            }
            snapshot.pop();
        })));
    let weak = hints.downgrade();
    view.buffer().connect_changed(move |_| {
        if let Some(hints) = weak.upgrade() {
            hints.queue_draw();
        }
    });
    let weak = hints.downgrade();
    view.connect_has_focus_notify(move |_| {
        if let Some(hints) = weak.upgrade() {
            hints.queue_draw();
        }
    });
    let weak = hints.downgrade();
    view.buffer().connect_has_selection_notify(move |_| {
        if let Some(hints) = weak.upgrade() {
            hints.queue_draw();
        }
    });
    if let Some(scroll) = view
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
    {
        for adjustment in [scroll.hadjustment(), scroll.vadjustment()] {
            let weak = hints.downgrade();
            adjustment.connect_value_changed(move |_| {
                if let Some(hints) = weak.upgrade() {
                    hints.queue_draw();
                }
            });
        }
    }
}

fn line(buffer: &gtk::TextBuffer, row: usize) -> Option<(gtk::TextIter, String)> {
    let start = buffer.iter_at_line(i32::try_from(row).ok()?)?;
    let mut end = start;
    if !end.ends_line() {
        end.forward_to_line_end();
    }
    Some((start, buffer.text(&start, &end, false).into()))
}
