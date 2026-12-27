//! Find inside the loaded conversation only. No access to the client,
//! composer buffer, approval tokens or history-list filter.
use super::{gtk, RenderedEntry};
use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{glib, pango};
use regex::Regex;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

#[path = "codex_navigation.rs"]
mod navigation;
#[path = "codex_occurrences.rs"]
mod occurrences;
#[path = "codex_turn_find.rs"]
mod turn_find;
use occurrences::{cursor, Spans, Step};
use turn_find::Turn;

#[derive(Clone, PartialEq)]
struct Hit {
    label: gtk::Label,
    range: std::ops::Range<usize>,
    ordinal: usize,
}

#[derive(Clone)]
pub(super) struct Query {
    turn: Turn,
    pattern: Regex,
    browse: bool,
}

struct IndexedLabel {
    label: gtk::Label,
    start: usize,
    spans: Spans,
}

#[derive(Default)]
pub(super) struct Hits {
    labels: Vec<IndexedLabel>,
}

impl Hits {
    fn len(&self) -> usize {
        self.labels
            .last()
            .map_or(0, |last| last.start + last.spans.len())
    }

    fn at(&self, query: &Query, ordinal: usize) -> Option<Hit> {
        let next = self.labels.partition_point(|label| label.start <= ordinal);
        let item = self.labels.get(next.checked_sub(1)?)?;
        let range = item
            .spans
            .at(ordinal - item.start, &query.pattern, || item.label.text())?;
        Some(Hit {
            label: item.label.clone(),
            range,
            ordinal,
        })
    }

    fn in_row(row: &RenderedEntry, query: &Query) -> Self {
        let mut hits = Self::default();
        // Individual activities repeat the caption in full at the top of
        // their details. Prefer that non-ellipsized copy. A grouped activity
        // has a separate summary title, which remains searchable.
        if let Some(cap) = &row.caption {
            if !row
                .details
                .strip_prefix(&row.text)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n'))
            {
                hits.add(cap, query);
            }
        }
        if let Some(body) = &row.body_label {
            hits.add(body, query);
        }
        if let Some(md) = &row.body_box {
            hits.markdown(md, query);
        }
        hits
    }

    fn add(&mut self, label: &gtk::Label, query: &Query) {
        if query.browse && !self.labels.is_empty() {
            return;
        }
        if let Some(spans) = Spans::index(label.text().as_str(), &query.pattern, query.browse) {
            self.labels.push(IndexedLabel {
                label: label.clone(),
                start: self.len(),
                spans,
            });
        }
    }

    // Only Markdown body labels are selectable. Skip language badges,
    // Copy buttons and file actions; match visible text across inline spans.
    fn markdown(&mut self, parent: &gtk::Box, query: &Query) {
        let mut child = parent.first_child();
        while let Some(widget) = child {
            if query.browse && !self.labels.is_empty() {
                break;
            }
            child = widget.next_sibling();
            if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                if label.is_selectable() {
                    self.add(label, query);
                }
            } else if let Some(inner) = widget.downcast_ref::<gtk::Box>() {
                self.markdown(inner, query);
            }
        }
    }
}

impl Hit {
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

    fn clear_highlight(&self) {
        let _notify = self.label.freeze_notify();
        self.label.set_attributes(None);
        if self.label.uses_markup() {
            // GTK 4.14 merges the highlight into the cached markup styles.
            // Reapplying identical markup is a no-op. Use the same visible
            // text in between to force a fresh parse without losing selection.
            let markup = self.label.label();
            self.label.set_text(&self.label.text());
            self.label.set_markup(&markup);
        }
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

fn literal(text: &str) -> Result<Option<Query>, ()> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if text.len() > 4096 {
        return Err(());
    }
    let (turn, term) = Turn::parse(text);
    Ok(Some(Query {
        turn,
        pattern: turn.pattern(term).ok_or(())?,
        browse: term.is_empty(),
    }))
}

const SCOPES: [&str; 5] = ["全部", "提问", "回复", "操作", "变更"];

fn in_scope(scope: u32, kind: &str, id: u64, item_type: &str) -> bool {
    match scope {
        0 => true,
        1 => kind == "user" && id != 0,
        2 => kind == "assistant",
        3 => kind == "activity",
        4 => kind == "activity" && item_type == "fileChange",
        _ => false,
    }
}

#[derive(Clone)]
pub(super) enum Destination {
    Bottom,
    Position {
        id: u64,
        offset: f64,
        fallback: f64,
    },
    ActiveMatch,
    LocateMatch {
        id: u64,
        query: Query,
        ordinal: usize,
    },
}

pub(super) struct MessageFind {
    pub(super) rows: RefCell<Vec<RenderedEntry>>,
    expanded: Rc<RefCell<HashSet<u64>>>,
    toggle: gtk::ToggleButton,
    leave_file: RefCell<Option<Box<dyn Fn()>>>,
    entry: gtk::SearchEntry,
    input: crate::find_input::FindInput,
    scope: gtk::DropDown,
    scope_focus: Cell<Option<glib::SourceId>>,
    locate: gtk::Button,
    count: gtk::Label,
    previous: gtk::Button,
    next: gtk::Button,
    document: gtk::Box,
    scroll: gtk::ScrolledWindow,
    query: RefCell<Option<Query>>,
    active: RefCell<Option<(u64, Hit)>>,
    revision: Cell<u64>,
    restore: RefCell<Option<Destination>>,
    navigation: navigation::Navigation,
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
        let navigation = navigation::Navigation::new(header);
        header.append(&toggle);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let entry = gtk::SearchEntry::new();
        let input = crate::find_input::FindInput::default();
        input.bind(&entry);
        entry.set_hexpand(true);
        entry.set_width_chars(8);
        entry.set_placeholder_text(Some("查找消息 · #3 或 #last 路径"));
        entry.set_tooltip_text(Some(
            "用 #3 限定第 3 问，用 #last 限定最新一问，空格后可加关键词。\nEnter 或 F3 逐处定位，Shift 反向。Alt+↑/↓ 切换消息，Alt+Home/End 跳到首尾，Alt+Enter 定位原文。",
        ));
        entry.update_property(&[gtk::accessible::Property::Label("查找消息内容")]);
        let scope = gtk::DropDown::from_strings(&SCOPES);
        scope.add_css_class("codex-scope");
        scope.set_tooltip_text(Some("提问只含已确认的消息，变更只查找文件变更记录及其差异"));
        scope.update_property(&[gtk::accessible::Property::Label("查找范围")]);
        let count = gtk::Label::new(None);
        count.set_accessible_role(gtk::AccessibleRole::Status);
        let button = |icon: &str, title: &str| {
            let button = gtk::Button::from_icon_name(icon);
            button.set_tooltip_text(Some(title));
            button.update_property(&[gtk::accessible::Property::Label(title)]);
            button.set_focus_on_click(false);
            button
        };
        let previous = button(
            "go-up-symbolic",
            "上一处（Shift+Enter），上一条消息用 Alt+↑",
        );
        let next = button("go-down-symbolic", "下一处（Enter），下一条消息用 Alt+↓");
        let locate = gtk::Button::with_label("定位原文");
        locate.set_tooltip_text(Some("退出查找，停在当前命中处阅读（Alt+Enter）"));
        locate.set_focus_on_click(false);
        let close = button("window-close-symbolic", "关闭查找（Esc）");
        bar.append(&scope);
        bar.append(&entry);
        bar.append(&count);
        bar.append(&previous);
        bar.append(&next);
        bar.append(&locate);
        bar.append(&close);
        bar.set_visible(false);
        outer.insert_child_after(&bar, scroll.prev_sibling().as_ref());

        let find = Rc::new(Self {
            rows: RefCell::new(Vec::new()),
            expanded,
            toggle: toggle.clone(),
            leave_file: RefCell::default(),
            entry,
            input,
            scope,
            scope_focus: Cell::new(None),
            locate,
            count,
            previous,
            next,
            document: document.clone(),
            scroll: scroll.clone(),
            query: RefCell::new(None),
            active: RefCell::new(None),
            revision: Cell::new(0),
            restore: RefCell::new(None),
            navigation,
        });
        find.connect_navigation(&toggle);
        find.select(Step::Keep, false);
        for (button, step) in [(&find.previous, Step::Previous), (&find.next, Step::Next)] {
            let weak = Rc::downgrade(&find);
            button.connect_clicked(move |_| {
                if let Some(find) = weak.upgrade() {
                    find.navigate(step);
                }
            });
        }
        let weak = Rc::downgrade(&find);
        let showing = toggle.downgrade();
        find.scope.connect_selected_notify(move |scope| {
            let Some(find) = weak.upgrade() else { return };
            let text = find.entry.text();
            if find.query.borrow().is_some() {
                find.reindex(false);
            }
            find.cancel_scope_focus();
            if !scope.is_mapped() {
                return;
            }
            // GTK returns focus to the dropdown when its popup closes.
            // Reclaim it only while that same search still owns the focus.
            let weak = weak.clone();
            let showing = showing.clone();
            let pending = glib::idle_add_local_once(move || {
                let Some(find) = weak.upgrade() else { return };
                find.scope_focus.take();
                if showing.upgrade().is_some_and(|toggle| toggle.is_active())
                    && find.entry.is_mapped()
                    && find.entry.text() == text
                    && (find.scope.has_focus() || find.scope.focus_child().is_some())
                {
                    find.entry.grab_focus();
                }
            });
            find.scope_focus.set(Some(pending));
        });
        // A stream or a prepended page may replace the selected occurrence
        // between pointer down and up. Never follow its replacement.
        let pressed = Rc::new(Cell::new(None));
        let press = gtk::GestureClick::new();
        press.set_name(Some("codex-message-locate"));
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&find);
        let armed = pressed.clone();
        press.connect_pressed(move |gesture, _, _, _| {
            if let Some(find) = weak.upgrade() {
                armed.set(Some(find.revision.get()));
            }
            gesture.set_state(gtk::EventSequenceState::Denied);
        });
        find.locate.add_controller(press);
        let weak = Rc::downgrade(&find);
        find.locate.connect_clicked(move |_| {
            if let Some(find) = weak.upgrade() {
                if pressed
                    .take()
                    .is_some_and(|revision| find.revision.get() != revision)
                {
                    return;
                }
                find.locate_result();
            }
        });
        let weak = Rc::downgrade(&find);
        find.entry
            .connect_notify_local(Some("text"), move |entry, _| {
                if let Some(find) = weak.upgrade() {
                    find.search(&entry.text());
                }
            });
        let weak = Rc::downgrade(&find);
        let editor = editor.downgrade();
        toggle.connect_toggled(move |toggle| {
            let Some(find) = weak.upgrade() else { return };
            bar.set_visible(toggle.is_active());
            if toggle.is_active() {
                find.leave_file();
                find.entry.grab_focus();
            } else {
                find.reset_query();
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
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(find) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if preview
                .upgrade()
                .is_some_and(|pane| pane.focus_child().is_some())
                || find
                    .entry
                    .root()
                    .and_then(|root| root.focus())
                    .is_some_and(|focus| focus.ancestor(gtk::Popover::static_type()).is_some())
                || find.input.composing()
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
            } else if mods == ModifierType::ALT_MASK && find.entry.focus_child().is_some() {
                match key {
                    Key::Return | Key::KP_Enter => find.locate_result(),
                    Key::Up => find.navigate(Step::PreviousMessage),
                    Key::Down => find.navigate(Step::NextMessage),
                    Key::Home => find.navigate(Step::First),
                    Key::End => find.navigate(Step::Last),
                    _ => return glib::Propagation::Proceed,
                }
            } else if (mods.is_empty() || mods == ModifierType::SHIFT_MASK)
                && (key == Key::F3
                    || (matches!(key, Key::Return | Key::KP_Enter)
                        && find.entry.focus_child().is_some()))
            {
                find.navigate(if mods.is_empty() {
                    Step::Next
                } else {
                    Step::Previous
                });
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
        row.hits = self
            .query
            .borrow()
            .as_ref()
            .filter(|_| in_scope(self.scope.selected(), &row.kind, row.id, &row.item_type))
            .map(|query| Hits::in_row(row, query));
    }

    fn navigate(self: &Rc<Self>, step: Step) {
        if !self.input.resume_preedit() {
            self.select(step, true);
        }
    }

    fn locate_result(self: &Rc<Self>) {
        if self.input.resume_preedit() {
            return;
        }
        let Some((id, hit)) = self.active.borrow().clone() else {
            return;
        };
        let Some(query) = self.query.borrow().clone() else {
            return;
        };
        if !self.toggle.is_active() || id == 0 {
            return;
        }
        let rows = self.rows.borrow();
        if rows
            .iter()
            .find(|row| row.id == id)
            .and_then(|row| row.hits.as_ref()?.at(&query, hit.ordinal))
            .as_ref()
            != Some(&hit)
        {
            return;
        }
        drop(rows);
        self.locate_message(
            id,
            Destination::LocateMatch {
                id,
                query,
                ordinal: hit.ordinal,
            },
        );
    }

    pub(super) fn on_reader_navigation(&self, leave: impl Fn() + 'static) {
        self.leave_file.replace(Some(Box::new(leave)));
    }

    fn leave_file(&self) {
        if let Some(leave) = self.leave_file.borrow().as_ref() {
            leave();
        }
    }

    pub(super) fn locate_reference(self: &Rc<Self>, id: u64) {
        self.locate_message(
            id,
            Destination::Position {
                id,
                offset: 0.0,
                fallback: self.scroll.vadjustment().value(),
            },
        );
    }

    fn locate_message(self: &Rc<Self>, id: u64, destination: Destination) {
        let rows = self.rows.borrow();
        let Some(row) = rows.iter().find(|row| row.id == id && id != 0) else {
            return;
        };
        // Only this explicit jump promotes a temporary reveal to a manual
        // fold choice. Close before scrolling so the viewport has its final size.
        if row.fold.is_some() {
            self.expanded.borrow_mut().insert(id);
            row.reveal(true, &self.expanded);
        }
        let question = row.question.is_some().then_some(id);
        drop(rows);
        self.restore.take();
        self.pause_reading(question);
        self.toggle.set_active(false);
        self.queue_scroll(destination);
    }

    fn search(self: &Rc<Self>, text: &str) {
        let query = literal(text).ok().flatten();
        let same_term = self
            .query
            .borrow()
            .as_ref()
            .zip(query.as_ref())
            .is_some_and(|(old, new)| old.pattern.as_str() == new.pattern.as_str());
        self.query.replace(query);
        self.reindex(!same_term);
    }

    fn reindex(self: &Rc<Self>, new_term: bool) {
        // Scope changes can reuse an existing label index. A stream edit
        // reindexes the changed row or invalidates it while out of scope.
        for row in self.rows.borrow_mut().iter_mut() {
            if new_term || row.hits.is_none() {
                self.index(row);
            }
        }
        self.select(if new_term { Step::NewTerm } else { Step::Keep }, true);
        self.reconcile_navigation(false, None);
    }

    fn select(self: &Rc<Self>, step: Step, navigate: bool) {
        if navigate {
            self.navigation.reading_search.set(false);
        }
        let reveal = !self.navigation.reading_search.get();
        let rows = self.rows.borrow();
        // Rows are indexed independently as they stream. Resolve the turn
        // against the current order after the complete update is available.
        let query = self.query.borrow();
        let mut active = self.active.borrow_mut();
        let old = active.as_ref().map(|(id, hit)| (*id, hit.ordinal));
        let old_id = old.map(|(id, _)| id);
        let selection = query.as_ref().and_then(|query| {
            let turn = query.turn;
            let bounds = turn.bounds(&rows, |row| row.question.is_some());
            let scoped = &rows[bounds];
            let scope = self.scope.selected();
            let counts = scoped.iter().map(|row| {
                let included = (turn == Turn::All || row.id != 0)
                    && in_scope(scope, &row.kind, row.id, &row.item_type);
                let len = if included {
                    row.hits.as_ref().map_or(0, Hits::len)
                } else {
                    0
                };
                (row.id, len)
            });
            let cursor = cursor(counts, old, step)?;
            let row = &scoped[cursor.row];
            let hit = row.hits.as_ref()?.at(query, cursor.ordinal)?;
            Some((row, hit, cursor))
        });
        let multiple = selection
            .as_ref()
            .is_some_and(|(_, _, cursor)| cursor.total > 1);
        self.previous.set_sensitive(multiple);
        self.next.set_sensitive(multiple);
        self.locate
            .set_sensitive(selection.as_ref().is_some_and(|(row, _, _)| row.id != 0));
        let (chosen, next) = if let Some((row, hit, cursor)) = selection {
            let unit = if query.as_ref().is_some_and(|q| q.browse) {
                "条"
            } else {
                "处"
            };
            self.count
                .set_text(&format!("{} / {} {unit}", cursor.index + 1, cursor.total));
            (Some(row), Some((row.id, hit)))
        } else {
            self.count.set_text(if query.is_some() {
                "未找到消息"
            } else if !self.entry.text().trim().is_empty() {
                "查找内容过长"
            } else {
                ""
            });
            (None, None)
        };
        if *active != next {
            self.revision.set(self.revision.get().wrapping_add(1));
        } else if !navigate {
            return;
        } else if let Some(row) = chosen {
            // F3 on the only hit also returns from manual reading.
            row.reveal(true, &self.expanded);
            self.queue_scroll(Destination::ActiveMatch);
            return;
        }
        if let Some((id, previous)) = active.take() {
            previous.clear_highlight();
            if chosen.is_none_or(|row| row.id != id) {
                if let Some(row) = rows.iter().find(|row| row.id == id) {
                    row.reveal(false, &self.expanded);
                }
            }
        }
        if let (Some(row), Some((_, hit))) = (chosen, &next) {
            if old_id.is_none() && reveal {
                self.restore
                    .borrow_mut()
                    .get_or_insert_with(|| self.anchor(&rows).unwrap_or(Destination::Bottom));
            }
            row.reveal(true, &self.expanded);
            hit.highlight();
            if reveal {
                self.queue_scroll(Destination::ActiveMatch);
            }
        } else if reveal {
            // An empty scope can be followed immediately by another scope,
            // before GTK has restored the pre-search viewport.
            let restore = if query.is_none() {
                self.restore.take()
            } else {
                self.restore.borrow().clone()
            };
            if let Some(restore) = restore {
                self.queue_scroll(restore);
            }
        }
        *active = next;
    }

    fn cancel_scope_focus(&self) {
        if let Some(pending) = self.scope_focus.take() {
            pending.remove();
        }
    }

    fn reset_query(&self) {
        self.input.cancel_preedit();
        self.entry.set_text("");
        self.scope.set_selected(0);
        self.cancel_scope_focus();
    }

    pub(super) fn reset(&self) {
        self.restore.take();
        self.reset_navigation();
        self.reset_query();
        self.expanded.borrow_mut().clear();
    }

    pub(super) fn anchor(&self, rows: &[RenderedEntry]) -> Option<Destination> {
        self.reading_position(rows)
    }

    pub(super) fn reconcile(self: &Rc<Self>, incoming: bool, anchor: Option<Destination>) {
        if self.query.borrow().is_some() {
            self.select(Step::Keep, false);
        }
        self.reconcile_navigation(incoming, anchor);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{append_entry, Entry, NativePreview};
    use super::*;

    #[test]
    fn conversation_query_is_literal_unicode_and_bounded() {
        let query = literal(" É.[界] ").unwrap().unwrap().pattern;
        assert_eq!(query.find("前é.[界]后").unwrap().as_str(), "é.[界]");
        assert!(!query.is_match("Éx界"));
        assert!(literal("  ").unwrap().is_none());
        assert!(literal(&"界".repeat(1400)).is_err());
    }

    #[test]
    fn narrow_search_excludes_pending_questions_and_unrelated_status() {
        assert!(in_scope(0, "user", 0, ""));
        assert!(in_scope(4, "activity", 42, "fileChange"));
        assert!(!in_scope(4, "activity", 42, "commandExecution"));
        assert!(!in_scope(4, "assistant", 42, "fileChange"));
        assert!(!in_scope(1, "user", 0, ""));
        for (index, kind) in [(1, "user"), (2, "assistant"), (3, "activity")] {
            assert!(in_scope(0, kind, 42, ""));
            for scope in 1..=3 {
                assert_eq!(in_scope(scope, kind, 42, ""), scope == index);
                assert!(!in_scope(scope, "status", 42, ""));
            }
        }
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn streaming_paths_preserve_history_widgets_selection_and_search() {
        gtk::init().unwrap();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let document = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&document)
            .vexpand(true)
            .build();
        let editor = gtk::TextView::new();
        editor.buffer().set_text("next draft");
        outer.append(&header);
        outer.append(&scroll);
        outer.append(&editor);
        let window = gtk::Window::builder()
            .child(&outer)
            .default_width(730)
            .default_height(580)
            .build();
        let expanded = Rc::new(RefCell::new(HashSet::new()));
        let find = MessageFind::install(
            &header,
            &outer,
            &scroll,
            &document,
            &editor,
            &gtk::Stack::new(),
            expanded.clone(),
        );
        let preview: NativePreview = Rc::new(|_, _| panic!("unrequested file preview"));
        let apply = |entries: &[Entry]| {
            super::super::update_entries(
                &find,
                &document,
                entries,
                false,
                &expanded,
                &preview,
                std::path::Path::new("/project"),
            )
        };
        let mut entries: Vec<_> = (1..=160)
            .map(|id| {
                let path = format!("src/file{id}.rs:10");
                let reply = id % 2 == 0;
                Entry {
                    id,
                    kind: if reply { "assistant" } else { "user" }.into(),
                    item_type: String::new(),
                    details: String::new(),
                    status: String::new(),
                    text: if reply {
                        format!(
                            "Found **needle** in [{id}]({path})\n\n~~~rust\n{}\n~~~",
                            "let token = 4;\n".repeat(90)
                        )
                    } else {
                        format!("Question {id}")
                    },
                    paths: if reply { vec![path] } else { vec![] },
                }
            })
            .collect();
        entries
            .last_mut()
            .unwrap()
            .text
            .push_str(&format!("\n\n{}", "long reply ".repeat(2800)));
        apply(&entries);
        window.present();
        find.toggle.set_active(true);
        find.entry.set_text("needle");
        let hit = find.active.borrow().as_ref().unwrap().1.label.clone();
        let first = find.rows.borrow()[0].root.clone();
        hit.select_region(0, 5);
        for n in 0..8 {
            let tail = entries.last_mut().unwrap();
            let path = format!("src/extra{n}.rs:3");
            tail.text.push_str(&format!(" [{n}]({path})"));
            tail.paths.push(path);
            assert!(apply(&entries));
        }
        assert_eq!(find.count.text(), "1 / 80 处");
        assert_eq!(find.rows.borrow()[0].root, first);
        assert_eq!(find.active.borrow().as_ref().unwrap().1.label, hit);
        assert_eq!(hit.selection_bounds(), Some((0, 5)));
        assert_eq!(find.rows.borrow().last().unwrap().paths.len(), 9);
        let buffer = editor.buffer();
        assert_eq!(
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), true),
            "next draft"
        );
        window.close();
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
        let has_style = |label: &gtk::Label, style| {
            label
                .layout()
                .attributes()
                .is_some_and(|attrs| attrs.attributes().iter().any(|attr| attr.type_() == style))
        };
        find.entry.set_text("Hello 界");
        assert_eq!(find.count.text(), "1 / 3 处");
        let text = find.entry.delegate().and_downcast::<gtk::Text>().unwrap();
        text.emit_by_name::<()>("preedit-changed", &[&"候选"]);
        assert!(find.input.composing());
        for key in [Key::Return, Key::Escape, Key::F3] {
            assert!(
                !keys.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &ModifierType::empty()])
            );
        }
        find.next.emit_clicked();
        find.locate.emit_clicked();
        assert_eq!(find.count.text(), "1 / 3 处");
        assert!(find.toggle.is_active());
        text.emit_by_name::<()>("preedit-changed", &[&""]);
        let press = find.locate.observe_controllers();
        let press = (0..press.n_items())
            .filter_map(|i| press.item(i).and_downcast::<gtk::GestureClick>())
            .find(|p| p.name().as_deref() == Some("codex-message-locate"))
            .unwrap();
        press.emit_by_name::<()>("pressed", &[&1i32, &1.0, &1.0]);
        let rich = find.active.borrow().as_ref().unwrap().1.label.clone();
        rich.select_region(0, 3);
        assert!(has_style(&rich, pango::AttrType::Background));
        find.next.emit_clicked();
        assert_eq!(find.count.text(), "2 / 3 处");
        // A release from the previous occurrence in the same label is stale.
        find.locate.emit_clicked();
        assert!(find.toggle.is_active());
        assert_eq!(find.active.borrow().as_ref().unwrap().1.label, rich);
        assert_eq!(
            find.active.borrow().as_ref().unwrap().1.range.start,
            "Hello 界 · ".len()
        );
        assert_eq!(rich.selection_bounds(), Some((0, 3)));
        assert!(has_style(&rich, pango::AttrType::Background));
        find.next.emit_clicked();
        assert!(!has_style(&rich, pango::AttrType::Background));
        assert!(has_style(&rich, pango::AttrType::Weight));
        assert_eq!(rich.selection_bounds(), Some((0, 3)));
        assert!(open(1) && open(2));
        assert_eq!(find.count.text(), "3 / 3 处");
        assert_eq!(*expanded.borrow(), HashSet::from([3]));
        append(4, "user", "hello 界", "");
        find.reconcile(true, None);
        assert_eq!(find.count.text(), "3 / 4 处");
        let selected = || find.active.borrow().as_ref().map(|(id, _)| *id);
        find.scope.set_selected(3);
        assert_eq!(find.count.text(), "1 / 1 处");
        assert_eq!(selected(), Some(2));
        assert!(find.rows.borrow()[0].hits.is_some());
        find.scope.set_selected(0);
        assert_eq!(find.count.text(), "3 / 4 处");
        find.scope.set_selected(1);
        assert_eq!(selected(), Some(4));
        assert!(!open(1) && open(2));
        find.scope.set_selected(2);
        assert_eq!(selected(), Some(1));
        find.scope.set_selected(0);
        find.navigate(Step::NextMessage);
        assert_eq!(selected(), Some(2));
        {
            let mut rows = find.rows.borrow_mut();
            rows[1].body_label.as_ref().unwrap().set_text("completed");
            find.index(&mut rows[1]);
        }
        find.reconcile(true, None);
        assert!(!open(1) && open(2));
        assert_eq!(find.count.text(), "1 / 3 处");
        find.entry.set_text("unsent draft");
        assert_eq!(find.count.text(), "未找到消息");
        assert!(!find.next.is_sensitive() && !find.previous.is_sensitive());
        find.entry.set_text("completed");
        assert!(open(1));
        find.scope.set_selected(4);
        assert!(selected().is_none());
        {
            let mut rows = find.rows.borrow_mut();
            rows[1].item_type = "fileChange".into();
            find.index(&mut rows[1]);
        }
        find.reconcile(true, None);
        assert_eq!(selected(), Some(2));
        assert!(open(1));
        find.scope.set_selected(0);
        find.entry.set_text("");
        assert!(!open(1) && open(2));
        assert!(find.active.borrow().is_none());
        let alt_enter = || {
            keys.emit_by_name::<bool>(
                "key-pressed",
                &[&Key::Return, &0u32, &ModifierType::ALT_MASK],
            )
        };
        append(0, "user", "unconfirmed", "");
        find.entry.set_text("#last");
        assert_eq!(selected(), Some(4));
        assert_eq!(find.count.text(), "1 / 1 条");
        find.entry.set_text("#1 hello 界");
        assert_eq!(selected(), Some(4));
        find.scope.set_selected(2);
        assert_eq!(selected(), None);
        find.scope.set_selected(0);
        find.entry.set_text("unconfirmed");
        assert_eq!(selected(), Some(0));
        assert!(!find.locate.is_sensitive() && alt_enter());
        assert_eq!(find.entry.text(), "unconfirmed");
        find.scope.set_selected(1);
        assert!(selected().is_none() && !find.locate.is_sensitive());
        find.scope.set_selected(3);
        find.entry.set_text("completed");
        assert!(find.locate.is_sensitive() && alt_enter());
        assert!(find.entry.text().is_empty() && !find.locate.is_sensitive());
        assert_eq!(find.scope.selected(), 0);
        assert!(open(1) && open(2));
        assert_eq!(*expanded.borrow(), HashSet::from([2, 3]));
        assert!(ctrl_f());
        append(10, "assistant", "回复 6", "");
        append(11, "assistant", "回复 16", "");
        find.scope.set_selected(2);
        find.entry.set_text("6");
        let first = find.active.borrow().as_ref().unwrap().1.label.clone();
        find.next.emit_clicked();
        let second = find.active.borrow().as_ref().unwrap().1.label.clone();
        assert!(!has_style(&first, pango::AttrType::Background));
        assert!(has_style(&second, pango::AttrType::Background));
        find.locate.emit_clicked();
        assert!(find.active.borrow().is_none());
        assert!(!has_style(&second, pango::AttrType::Background));
        assert!(!has_style(&second, pango::AttrType::Foreground));
        assert_eq!(second.text(), "回复 16");
        assert!(ctrl_f());
        find.scope.set_selected(3);
        find.entry.set_text("Shell");
        assert_eq!(selected(), Some(2));
        text.emit_by_name::<()>("preedit-changed", &[&"候选"]);
        find.reset();
        assert!(!find.input.resume_preedit());
        find.locate.emit_clicked();
        assert!(find.active.borrow().is_none() && expanded.borrow().is_empty());
        assert_eq!(find.scope.selected(), 0);
        let buffer = editor.buffer();
        assert_eq!(
            buffer.text(&buffer.start_iter(), &buffer.end_iter(), false),
            "unsent draft"
        );
    }
}
