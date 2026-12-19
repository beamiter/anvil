//! Find inside the loaded conversation only. No access to the client,
//! composer buffer, approval tokens or history-list filter.
use super::{gtk, RenderedEntry};
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{glib, pango};
use regex::{Regex, RegexBuilder};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

#[derive(Clone, PartialEq)]
pub(super) struct Hit {
    label: gtk::Label,
    range: std::ops::Range<usize>,
}

impl Hit {
    fn in_label(label: &gtk::Label, query: &Regex) -> Option<Self> {
        let range = query.find(label.text().as_str())?.range();
        Some(Self {
            label: label.clone(),
            range,
        })
    }

    // Only Markdown body labels are selectable. Skip language badges,
    // Copy buttons and file actions; match visible text across inline spans.
    fn in_markdown(parent: &gtk::Box, query: &Regex) -> Option<Self> {
        let mut child = parent.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            let hit = if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                label
                    .is_selectable()
                    .then(|| Self::in_label(label, query))
                    .flatten()
            } else {
                widget
                    .downcast_ref::<gtk::Box>()
                    .and_then(|b| Self::in_markdown(b, query))
            };
            if hit.is_some() {
                return hit;
            }
        }
        None
    }

    fn highlight(&self) {
        // Pango's extra label attributes keep the Markdown markup and GTK
        // text selection intact. Regex offsets are UTF-8 bytes, as in Pango.
        let attrs = pango::AttrList::new();
        for mut color in [
            pango::AttrColor::new_background(65535, 53970, 21331),
            pango::AttrColor::new_foreground(5140, 5140, 5140),
        ] {
            color.set_start_index(self.range.start as u32);
            color.set_end_index(self.range.end as u32);
            attrs.insert(color);
        }
        self.label.set_attributes(Some(&attrs));
    }
}

impl RenderedEntry {
    fn reveal(&self, active: bool, expanded: &RefCell<HashSet<u64>>) {
        if let Some((fold, handler)) = &self.fold {
            // Search expansion must never overwrite the user's fold choice.
            let open = active || expanded.borrow().contains(&self.id);
            fold.block_signal(handler);
            fold.set_expanded(open);
            fold.unblock_signal(handler);
        }
    }
}

fn literal(text: &str) -> Result<Option<Regex>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if text.len() > 4096 {
        return Err(());
    }
    RegexBuilder::new(&regex::escape(text))
        .case_insensitive(true)
        .build()
        .map(Some)
        .map_err(|_| ())
}

fn cursor(ids: &[u64], selected: Option<u64>, step: i32) -> Option<usize> {
    if ids.is_empty() {
        return None;
    }
    let index = ids.iter().position(|&id| Some(id) == selected).unwrap_or(0);
    Some((index as i32 + step).rem_euclid(ids.len() as i32) as usize)
}

enum Destination {
    Bottom,
    Position(f64),
    Match(Hit),
}

pub(super) struct MessageFind {
    pub(super) rows: RefCell<Vec<RenderedEntry>>,
    expanded: Rc<RefCell<HashSet<u64>>>,
    entry: gtk::SearchEntry,
    count: gtk::Label,
    previous: gtk::Button,
    next: gtk::Button,
    document: gtk::Box,
    scroll: gtk::ScrolledWindow,
    query: RefCell<Option<Regex>>,
    active: RefCell<Option<(u64, Hit)>>,
    restore: Cell<Option<Destination>>,
    generation: Rc<Cell<u64>>,
}

impl MessageFind {
    pub(super) fn install(
        header: &gtk::Box,
        outer: &gtk::Box,
        scroll: &gtk::ScrolledWindow,
        document: &gtk::Box,
        editor: &gtk::TextView,
        preview: &gtk::Stack,
        expanded: Rc<RefCell<HashSet<u64>>>,
    ) -> Rc<Self> {
        let toggle = gtk::ToggleButton::with_label("查找消息");
        toggle.set_tooltip_text(Some("在当前对话中查找消息（Ctrl+F）"));
        header.append(&toggle);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let entry = gtk::SearchEntry::new();
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("查找已加载的消息与操作详情…"));
        entry.update_property(&[gtk::accessible::Property::Label("查找消息内容")]);
        let count = gtk::Label::new(None);
        count.set_accessible_role(gtk::AccessibleRole::Status);
        let button = |icon: &str, title: &str| {
            let button = gtk::Button::from_icon_name(icon);
            button.set_tooltip_text(Some(title));
            button.update_property(&[gtk::accessible::Property::Label(title)]);
            button.set_focus_on_click(false);
            button
        };
        let previous = button("go-up-symbolic", "上一条（Shift+Enter）");
        let next = button("go-down-symbolic", "下一条（Enter）");
        let close = button("window-close-symbolic", "关闭查找（Esc）");
        bar.append(&entry);
        bar.append(&count);
        bar.append(&previous);
        bar.append(&next);
        bar.append(&close);
        bar.set_visible(false);
        outer.insert_child_after(&bar, scroll.prev_sibling().as_ref());

        let find = Rc::new(Self {
            rows: RefCell::new(Vec::new()),
            expanded,
            entry,
            count,
            previous,
            next,
            document: document.clone(),
            scroll: scroll.clone(),
            query: RefCell::new(None),
            active: RefCell::new(None),
            restore: Cell::new(None),
            generation: Rc::new(Cell::new(0)),
        });
        find.select(0, false);
        for (button, step) in [(&find.previous, -1), (&find.next, 1)] {
            let weak = Rc::downgrade(&find);
            button.connect_clicked(move |_| {
                if let Some(find) = weak.upgrade() {
                    find.select(step, true);
                }
            });
        }
        let weak = Rc::downgrade(&find);
        find.entry
            .connect_notify_local(Some("text"), move |entry, _| {
                if let Some(find) = weak.upgrade() {
                    find.search(&entry.text());
                }
            });
        let entry = find.entry.clone();
        let editor = editor.downgrade();
        toggle.connect_toggled(move |toggle| {
            bar.set_visible(toggle.is_active());
            if toggle.is_active() {
                entry.grab_focus();
            } else {
                entry.set_text("");
                if let Some(editor) = editor.upgrade() {
                    editor.grab_focus();
                }
            }
        });
        let hide = toggle.downgrade();
        close.connect_clicked(move |_| {
            if let Some(toggle) = hide.upgrade() {
                toggle.set_active(false);
            }
        });
        // Disabling the history dropdown during resume can leave the window
        // without focused children. Capture there, except in the file preview.
        let keys = gtk::EventControllerKey::new();
        keys.set_name(Some("codex-message-find"));
        let preview = preview.downgrade();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&find);
        let escape = Rc::new(Cell::new(false));
        let held = escape.clone();
        let dismiss = toggle.downgrade();
        // Let the input method commit or cancel a candidate with Enter/Esc
        // before these keys can navigate or close the search bar.
        let composing = Rc::new(Cell::new(false));
        if let Some(text) = find.entry.delegate().and_downcast::<gtk::Text>() {
            let active = composing.clone();
            text.connect_preedit_changed(move |_, value| active.set(!value.is_empty()));
        }
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(find) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if preview
                .upgrade()
                .is_some_and(|pane| pane.focus_child().is_some())
                || composing.get() && find.entry.focus_child().is_some()
            {
                return glib::Propagation::Proceed;
            }
            let mods = super::shortcut_modifiers(state);
            if mods == ModifierType::CONTROL_MASK && matches!(key, Key::f | Key::F) {
                toggle.set_active(true);
                find.entry.grab_focus();
                find.entry.select_region(0, -1);
            } else if !toggle.is_active() {
                return glib::Propagation::Proceed;
            } else if key == Key::Escape && mods.is_empty() {
                // Close on key-up so holding Escape cannot interrupt a turn.
                held.set(true);
            } else if (mods.is_empty() || mods == ModifierType::SHIFT_MASK)
                && (key == Key::F3
                    || (matches!(key, Key::Return | Key::KP_Enter)
                        && find.entry.focus_child().is_some()))
            {
                find.select(if mods.is_empty() { 1 } else { -1 }, true);
            } else {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
        keys.connect_key_released(move |_, key, _, _| {
            if key == Key::Escape && escape.replace(false) {
                if let Some(toggle) = dismiss.upgrade() {
                    toggle.set_active(false);
                }
            }
        });
        if let Some(window) = outer.root().and_downcast::<gtk::Window>() {
            window.add_controller(keys);
        } else {
            outer.add_controller(keys);
        }
        find
    }

    pub(super) fn index(&self, row: &mut RenderedEntry) {
        row.hit = self.query.borrow().as_ref().and_then(|query| {
            row.body_label
                .as_ref()
                .and_then(|body| Hit::in_label(body, query))
                .or_else(|| {
                    row.caption
                        .as_ref()
                        .and_then(|cap| Hit::in_label(cap, query))
                })
                .or_else(|| {
                    row.body_box
                        .as_ref()
                        .and_then(|md| Hit::in_markdown(md, query))
                })
        });
    }

    fn search(&self, text: &str) {
        let query = literal(text);
        let invalid = query.is_err();
        self.query.replace(query.ok().flatten());
        for row in self.rows.borrow_mut().iter_mut() {
            self.index(row);
        }
        self.select(0, true);
        if invalid {
            self.count.set_text("查找内容过长");
        }
    }

    fn select(&self, step: i32, navigate: bool) {
        let rows = self.rows.borrow();
        let ids: Vec<_> = rows
            .iter()
            .filter(|row| row.hit.is_some())
            .map(|row| row.id)
            .collect();
        let mut active = self.active.borrow_mut();
        let old_id = active.as_ref().map(|(id, _)| *id);
        let index = cursor(&ids, old_id, step);
        self.previous.set_sensitive(ids.len() > 1);
        self.next.set_sensitive(ids.len() > 1);
        if let Some(index) = index {
            self.count
                .set_text(&format!("{} / {} 条", index + 1, ids.len()));
        } else {
            self.count.set_text(if self.query.borrow().is_some() {
                "未找到消息"
            } else {
                ""
            });
        }
        let chosen = index.and_then(|i| rows.iter().find(|row| row.id == ids[i]));
        let next = chosen.and_then(|row| row.hit.clone().map(|hit| (row.id, hit)));
        if !navigate && *active == next {
            return;
        }
        if let Some((id, previous)) = active.take() {
            previous.label.set_attributes(None);
            if let Some(row) = rows.iter().find(|row| row.id == id) {
                row.reveal(false, &self.expanded);
            }
        }
        if let (Some(row), Some((_, hit))) = (chosen, &next) {
            if old_id.is_none() {
                let adj = self.scroll.vadjustment();
                self.restore.set(Some(
                    if adj.value() + adj.page_size() >= adj.upper() - 24.0 {
                        Destination::Bottom
                    } else {
                        Destination::Position(adj.value())
                    },
                ));
            }
            row.reveal(true, &self.expanded);
            hit.highlight();
            self.queue_scroll(Destination::Match(hit.clone()));
        } else if let Some(restore) = self.restore.take() {
            self.queue_scroll(restore);
        }
        *active = next;
    }

    pub(super) fn reset(&self) {
        self.restore.take();
        self.generation.set(self.generation.get().wrapping_add(1));
        self.entry.set_text("");
        self.expanded.borrow_mut().clear();
    }

    pub(super) fn reconcile(&self, follow: bool) {
        if self.query.borrow().is_some() {
            self.select(0, false);
        } else if follow {
            self.queue_scroll(Destination::Bottom);
        }
    }

    fn queue_scroll(&self, destination: Destination) {
        // The first tick precedes allocation. A later query or thread switch
        // supersedes this jump even if the old label is still alive.
        let generation = self.generation.clone();
        let request = generation.get().wrapping_add(1);
        generation.set(request);
        let document = self.document.downgrade();
        let allocated = Cell::new(false);
        self.scroll.add_tick_callback(move |scroll, _| {
            if generation.get() != request {
                return glib::ControlFlow::Break;
            }
            if !allocated.replace(true) {
                return glib::ControlFlow::Continue;
            }
            let adj = scroll.vadjustment();
            match &destination {
                Destination::Bottom => adj.set_value(adj.upper() - adj.page_size()),
                Destination::Position(value) => adj.set_value(*value),
                Destination::Match(hit) => {
                    if let Some(bounds) = document
                        .upgrade()
                        .and_then(|doc| hit.label.compute_bounds(&doc))
                    {
                        let line = hit.label.layout().index_to_pos(hit.range.start as i32);
                        let y = bounds.y() as f64
                            + hit.label.layout_offsets().1 as f64
                            + line.y() as f64 / pango::SCALE as f64;
                        adj.set_value(y - adj.page_size() / 3.0);
                    }
                }
            }
            glib::ControlFlow::Break
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::{append_entry, Entry, NativePreview};
    use super::*;

    #[test]
    fn conversation_query_is_literal_unicode_and_bounded() {
        let query = literal(" É.[界] ").unwrap().unwrap();
        assert_eq!(query.find("前é.[界]后").unwrap().as_str(), "é.[界]");
        assert!(!query.is_match("Éx界"));
        assert!(literal("  ").unwrap().is_none());
        assert!(literal(&"界".repeat(1400)).is_err());
    }

    #[test]
    fn navigation_wraps_and_preserves_identity_when_history_changes() {
        assert_eq!(cursor(&[], None, 1), None);
        assert_eq!(cursor(&[3, 7], None, 0), Some(0));
        assert_eq!(cursor(&[3, 7], Some(3), -1), Some(1));
        assert_eq!(cursor(&[3, 7], Some(7), 1), Some(0));
        assert_eq!(cursor(&[12, 3, 7, 9], Some(7), 0), Some(2));
        assert_eq!(cursor(&[12, 3, 9], Some(7), 0), Some(0));
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn loaded_messages_track_streams_without_changing_manual_folds_or_drafts() {
        gtk::init().unwrap();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let scroll = gtk::ScrolledWindow::new();
        let document = gtk::Box::new(gtk::Orientation::Vertical, 4);
        scroll.set_child(Some(&document));
        let editor = gtk::TextView::new();
        editor.buffer().set_text("unsent draft");
        outer.append(&header);
        outer.append(&scroll);
        outer.append(&editor);
        let window = gtk::Window::new();
        let preview_stack = gtk::Stack::new();
        let preview_input = gtk::Entry::new();
        preview_stack.add_child(&preview_input);
        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.set_start_child(Some(&outer));
        paned.set_end_child(Some(&preview_stack));
        window.set_child(Some(&paned));
        let expanded = Rc::new(RefCell::new(HashSet::from([3])));
        let find = MessageFind::install(
            &header,
            &outer,
            &scroll,
            &document,
            &editor,
            &preview_stack,
            expanded.clone(),
        );
        let controllers = window.observe_controllers();
        let keys = (0..controllers.n_items())
            .filter_map(|i| {
                controllers
                    .item(i)
                    .and_downcast::<gtk::EventControllerKey>()
            })
            .find(|c| c.name().as_deref() == Some("codex-message-find"))
            .unwrap();
        let ctrl_f = || {
            keys.emit_by_name::<bool>(
                "key-pressed",
                &[&Key::f, &0u32, &ModifierType::CONTROL_MASK],
            )
        };
        GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
        assert!(ctrl_f());
        assert!(find.entry.focus_child().is_some());
        preview_input.grab_focus();
        assert!(!ctrl_f());
        find.entry.grab_focus();
        let preview: NativePreview = Rc::new(|_, _| panic!("search cannot open files"));
        let append = |id, kind: &str, text: &str, details: &str| {
            let entry = Entry {
                id,
                kind: kind.into(),
                text: text.into(),
                details: details.into(),
                paths: vec![],
                status: String::new(),
                item_type: String::new(),
            };
            let mut row = append_entry(
                &document,
                &entry,
                &expanded,
                &preview,
                std::path::Path::new("/tmp"),
            );
            find.index(&mut row);
            find.rows.borrow_mut().push(row);
        };
        append(1, "assistant", "**Hel**lo 界 · HELLO 界", "");
        append(2, "activity", "Shell", "hello 界");
        append(3, "activity", "Diff", "unrelated");
        let open = |index: usize| {
            find.rows.borrow()[index]
                .fold
                .as_ref()
                .unwrap()
                .0
                .is_expanded()
        };
        find.entry.set_text("Hello 界");
        assert_eq!(find.count.text(), "1 / 2 条");
        find.next.emit_clicked();
        assert!(open(1) && open(2));
        assert_eq!(find.count.text(), "2 / 2 条");
        assert_eq!(*expanded.borrow(), HashSet::from([3]));
        append(4, "user", "hello 界", "");
        find.reconcile(true);
        assert_eq!(find.count.text(), "2 / 3 条");
        {
            let mut rows = find.rows.borrow_mut();
            rows[1].body_label.as_ref().unwrap().set_text("completed");
            find.index(&mut rows[1]);
        }
        find.reconcile(true);
        assert!(!open(1) && open(2));
        assert_eq!(find.count.text(), "1 / 2 条");
        find.entry.set_text("unsent draft");
        assert_eq!(find.count.text(), "未找到消息");
        assert!(!find.next.is_sensitive() && !find.previous.is_sensitive());
        find.entry.set_text("completed");
        assert!(open(1));
        find.entry.set_text("");
        assert!(!open(1) && open(2));
        assert!(find.active.borrow().is_none());
        let buffer = editor.buffer();
        assert_eq!(
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), false),
            "unsent draft"
        );
    }
}
