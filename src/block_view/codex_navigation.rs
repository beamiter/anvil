//! The search bar, history loader and question controls share a single
//! scroll destination. User scrolling always wins over a queued jump.
use super::{gtk, Destination, Hit, Hits, MessageFind, RenderedEntry};
use gtk::prelude::*;
use gtk::{glib, pango};
use std::cell::Cell;
use std::rc::Rc;

fn question_preview(text: &str) -> String {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word[..word.floor_char_boundary(128)]);
        if line.len() > 120 {
            break;
        }
    }
    if line.is_empty() {
        return "（无文字）".into();
    }
    jterm_core::review_input::safe_inline_display(&line, 120)
}

pub(super) struct Navigation {
    directory: gtk::MenuButton,
    questions: gtk::ListBox,
    previous: gtk::Button,
    next: gtk::Button,
    latest: gtk::Button,
    selected: Cell<Option<u64>>,
    following: Cell<bool>,
    pub(super) reading_search: Cell<bool>,
    applying: Cell<bool>,
    locating: Cell<bool>,
    generation: Cell<u64>,
}

impl Navigation {
    pub(super) fn new(header: &gtk::Box) -> Self {
        let directory = gtk::MenuButton::builder()
            .label("提问目录 0")
            .tooltip_text("还没有已确认的提问")
            .sensitive(false)
            .build();
        let questions = gtk::ListBox::new();
        // PolicyType::Never makes GTK use the child's minimum width. A
        // single-line ellipsized label alone can shrink to just one glyph.
        questions.set_width_request(352);
        questions.update_property(&[gtk::accessible::Property::Label("已加载的提问")]);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(320)
            .propagate_natural_height(true)
            .child(&questions)
            .build();
        let popup = gtk::Popover::new();
        popup.add_css_class("codex-directory");
        popup.set_child(Some(&scroll));
        directory.set_popover(Some(&popup));
        let button = |label: &str, hint: &str| {
            let button = gtk::Button::with_label(label);
            button.set_tooltip_text(Some(hint));
            button.update_property(&[gtk::accessible::Property::Label(hint)]);
            button.set_focus_on_click(false);
            button.set_sensitive(false);
            button
        };
        let previous = button("上一问", "定位到上一条已加载的提问");
        let next = button("下一问", "定位到下一条已加载的提问");
        let latest = button("回到最新", "回到最新消息并跟随回复");
        let group = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        group.add_css_class("linked");
        group.append(&directory);
        group.append(&previous);
        group.append(&next);
        header.append(&group);
        header.append(&latest);
        Self {
            directory,
            questions,
            previous,
            next,
            latest,
            selected: Cell::new(None),
            following: Cell::new(true),
            reading_search: Cell::new(false),
            applying: Cell::new(false),
            locating: Cell::new(false),
            generation: Cell::new(0),
        }
    }

    fn unread(&self, unread: bool) {
        if self.latest.has_css_class("suggested-action") == unread {
            return;
        }
        let hint = if unread {
            self.latest.add_css_class("suggested-action");
            self.latest.set_label("有新消息 ↓");
            "有新消息，回到最新并跟随回复"
        } else {
            self.latest.remove_css_class("suggested-action");
            self.latest.set_label("回到最新");
            "回到最新消息并跟随回复"
        };
        self.latest.set_tooltip_text(Some(hint));
        self.latest
            .update_property(&[gtk::accessible::Property::Label(hint)]);
    }

    fn invalidate(&self) -> u64 {
        self.locating.set(false);
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        generation
    }
}

impl MessageFind {
    pub(super) fn connect_navigation(self: &Rc<Self>, toggle: &gtk::ToggleButton) {
        let nav = &self.navigation;
        let weak = Rc::downgrade(self);
        nav.directory.popover().unwrap().connect_show(move |_| {
            if let Some(find) = weak.upgrade() {
                find.populate_directory();
            }
        });
        let weak = Rc::downgrade(self);
        let search = toggle.downgrade();
        nav.questions.connect_row_activated(move |list, row| {
            let Some(find) = weak.upgrade() else { return };
            // A delayed keyboard activation must not select the same ordinal
            // in a newly opened conversation or a prepended page.
            if !find.navigation.directory.is_active()
                || row.parent().as_ref() != Some(list.upcast_ref())
            {
                return;
            }
            let id = find
                .rows
                .borrow()
                .iter()
                .filter(|r| r.question.is_some())
                .nth(row.index() as usize)
                .map(|r| r.id);
            if let Some(id) = id {
                find.navigation.directory.popdown();
                if let Some(toggle) = search.upgrade() {
                    toggle.set_active(false);
                }
                find.go_to_question(id);
            }
        });
        for (button, previous) in [(&nav.previous, true), (&nav.next, false)] {
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(find) = weak.upgrade() {
                    find.jump_question(previous);
                }
            });
        }
        let weak = Rc::downgrade(self);
        let toggle = toggle.downgrade();
        nav.latest.connect_clicked(move |_| {
            if let Some(find) = weak.upgrade() {
                if let Some(toggle) = toggle.upgrade() {
                    toggle.set_active(false);
                }
                find.leave_file();
                find.reset_navigation();
                find.queue_scroll(Destination::Bottom);
                find.refresh_navigation();
            }
        });
        let adjustment = self.scroll.vadjustment();
        let last_value = Cell::new(adjustment.value());
        let weak = Rc::downgrade(self);
        adjustment.connect_value_changed(move |adj| {
            let Some(find) = weak.upgrade() else { return };
            let nav = &find.navigation;
            let previous = last_value.replace(adj.value());
            let end = adj.upper() - adj.page_size();
            // Trimming a long history prefix can put the old value outside
            // the new range. GTK clamps it before the next frame can restore
            // the retained row. This is not a request to resume following.
            if nav.applying.get() || (previous > end && adj.value() >= end - 1.0) {
                return;
            }
            nav.invalidate();
            if find.query.borrow().is_some() {
                // A streaming Markdown hit may replace its label on every
                // token. Keep highlighting it without stealing the viewport.
                nav.reading_search.set(true);
            } else {
                find.set_question(None);
                nav.following
                    .set(adj.value() + adj.page_size() >= adj.upper() - 1.0);
                if nav.following.get() {
                    nav.unread(false);
                }
            }
            find.refresh_navigation();
        });
        let weak = Rc::downgrade(self);
        let last_page = Cell::new(adjustment.page_size());
        let last_width = Cell::new(self.scroll.width());
        adjustment.connect_changed(move |adj| {
            let Some(find) = weak.upgrade() else { return };
            // GtkViewport emits changed during allocation. Mutating the
            // adjustment here can move the thumb but leave the document
            // painted at the previous offset. Follow after allocation, only
            // when the new geometry actually leaves a gap below the reader.
            let nav = &find.navigation;
            let shrank = last_page.replace(adj.page_size()) > adj.page_size();
            let width = find.scroll.width();
            let reflowed = last_width.replace(width) != width;
            if nav.following.get()
                && !nav.applying.get()
                && find.query.borrow().is_none()
                && adj.value() + adj.page_size() < adj.upper()
            {
                find.queue_scroll(Destination::Bottom);
            } else if (shrank || reflowed)
                && !nav.applying.get()
                && !nav.reading_search.get()
                && find.active.borrow().is_some()
            {
                // Both an approval card and a width change can move a
                // wrapped hit out of view. Respect a reader's manual scroll.
                find.queue_scroll(Destination::ActiveMatch);
            }
            find.refresh_navigation();
        });
    }

    pub(super) fn reset_navigation(&self) {
        self.navigation.directory.popdown();
        self.navigation.invalidate();
        self.navigation.following.set(true);
        self.navigation.reading_search.set(false);
        self.set_question(None);
        self.navigation.unread(false);
    }

    fn top(&self, row: &RenderedEntry) -> Option<f64> {
        row.root
            .compute_bounds(&self.document)
            .map(|bounds| f64::from(bounds.y()))
    }

    // IDs survive prepending older turns, but their numeric order does not
    // describe document order. Preserve even a partially visible long row.
    pub(super) fn reading_position(&self, rows: &[RenderedEntry]) -> Option<Destination> {
        if self.navigation.following.get() && !self.navigation.reading_search.get() {
            return None;
        }
        let fallback = self.scroll.vadjustment().value();
        let index = rows.partition_point(|row| self.top(row).is_some_and(|top| top <= fallback));
        let row = rows.get(index.saturating_sub(1))?;
        Some(Destination::Position {
            id: row.id,
            offset: fallback - self.top(row)?,
            fallback,
        })
    }

    // Keep an explicit cursor when the last few questions are all visible
    // together and GTK clamps their different destinations to the same value.
    fn neighbours(&self, rows: &[RenderedEntry]) -> (Option<u64>, Option<u64>) {
        let nav = &self.navigation;
        let selected = nav
            .selected
            .get()
            .and_then(|id| rows.iter().position(|r| r.id == id));
        let index = selected.unwrap_or_else(|| {
            if nav.following.get() {
                return rows.len();
            }
            let y = self.scroll.vadjustment().value();
            rows.partition_point(|row| self.top(row).is_some_and(|top| top < y - 1.0))
        });
        let question = |row: &RenderedEntry| row.question.as_ref().map(|_| row.id);
        (
            rows[..index].iter().rev().find_map(question),
            rows[index + usize::from(selected.is_some())..]
                .iter()
                .find_map(question),
        )
    }

    fn jump_question(self: &Rc<Self>, previous: bool) {
        if self.query.borrow().is_some() {
            return;
        }
        let (before, after) = self.neighbours(&self.rows.borrow());
        if let Some(id) = if previous { before } else { after } {
            self.go_to_question(id);
        }
    }

    pub(super) fn pause_reading(&self, question: Option<u64>) {
        self.set_question(question);
        self.navigation.following.set(false);
        self.navigation.reading_search.set(false);
        self.refresh_navigation();
    }

    fn go_to_question(self: &Rc<Self>, id: u64) {
        self.leave_file();
        self.pause_reading(Some(id));
        self.queue_scroll(Destination::Position {
            id,
            offset: 0.0,
            fallback: self.scroll.vadjustment().value(),
        });
    }

    // Allocate preview widgets only while reading the directory. Tokens in a
    // streamed answer must leave both keyboard focus and list scroll intact.
    pub(in super::super) fn refresh_directory(&self) {
        let nav = &self.navigation;
        let count = self
            .rows
            .borrow()
            .iter()
            .filter(|r| r.question.is_some())
            .count();
        nav.directory.set_label(&format!("提问目录 {count}"));
        nav.directory.set_tooltip_text(Some(if count == 0 {
            "还没有已确认的提问"
        } else {
            "查看已加载的提问，选择一条即可定位"
        }));
        nav.directory.set_sensitive(count != 0);
        if nav.directory.is_active() && count != 0 {
            self.populate_directory();
        } else {
            nav.directory.popdown();
            nav.questions.remove_all();
        }
    }

    fn populate_directory(&self) {
        let nav = &self.navigation;
        nav.questions.remove_all();
        for (index, row) in self
            .rows
            .borrow()
            .iter()
            .filter(|r| r.question.is_some())
            .enumerate()
        {
            let title = format!("{}.  {}", index + 1, question_preview(&row.text));
            let label = gtk::Label::builder()
                .label(&title)
                .xalign(0.0)
                .single_line_mode(true)
                .ellipsize(pango::EllipsizeMode::End)
                .margin_start(8)
                .margin_end(8)
                .margin_top(6)
                .margin_bottom(6)
                .build();
            nav.questions.append(&label);
            if nav.selected.get() == Some(row.id) {
                label.add_css_class("heading");
                nav.questions
                    .select_row(nav.questions.row_at_index(index as i32).as_ref());
            }
        }
        if let Some(selected) = nav.questions.selected_row() {
            // The popover has not allocated its new rows at show time.
            selected.add_tick_callback(|row, _| {
                if row.height() == 0 {
                    return glib::ControlFlow::Continue;
                }
                row.grab_focus();
                glib::ControlFlow::Break
            });
        }
    }

    pub(super) fn refresh_navigation(&self) {
        let Ok(rows) = self.rows.try_borrow() else {
            return;
        };
        let nav = &self.navigation;
        let searching = self.query.borrow().is_some();
        let (before, after) = self.neighbours(&rows);
        nav.previous.set_sensitive(!searching && before.is_some());
        nav.next.set_sensitive(!searching && after.is_some());
        nav.latest
            .set_sensitive(!rows.is_empty() && (searching || !nav.following.get()));
    }

    fn set_question(&self, id: Option<u64>) {
        let old = self.navigation.selected.replace(id);
        if old.is_none() && id.is_none() {
            return;
        }
        let Ok(rows) = self.rows.try_borrow() else {
            return;
        };
        if let Some(role) = rows
            .iter()
            .find(|r| Some(r.id) == old)
            .and_then(|r| r.question.as_ref())
        {
            role.set_text("你");
        }
        if let Some(role) = rows
            .iter()
            .find(|r| Some(r.id) == id)
            .and_then(|r| r.question.as_ref())
        {
            role.set_text("你 · 当前提问");
        } else {
            self.navigation.selected.set(None);
        }
    }

    pub(super) fn reconcile_navigation(
        self: &Rc<Self>,
        incoming: bool,
        anchor: Option<Destination>,
    ) {
        let nav = &self.navigation;
        if anchor.is_some() {
            self.set_question(nav.selected.get());
        }
        if self.query.borrow().is_none() && nav.following.get() {
            self.queue_scroll(Destination::Bottom);
        } else {
            if incoming {
                nav.unread(true);
            }
            // A stream can replace a label after Locate and before the
            // next allocation. Restoring the old viewport would undo the
            // user's explicit jump. A user scroll invalidates either one.
            if !nav.locating.get() && (self.active.borrow().is_none() || nav.reading_search.get()) {
                if let Some(anchor) = anchor {
                    self.queue_scroll(anchor);
                }
            }
        }
        self.refresh_navigation();
    }

    fn scroll_to_match(&self, hit: &Hit, adj: &gtk::Adjustment) {
        let Some(bounds) = hit.label.compute_bounds(&self.document) else {
            return;
        };
        let line = hit.label.layout().index_to_pos(hit.range.start as i32);
        let y = f64::from(bounds.y())
            + f64::from(hit.label.layout_offsets().1)
            + f64::from(line.y()) / f64::from(pango::SCALE);
        adj.set_value(y - adj.page_size() / 3.0);
    }

    pub(super) fn queue_scroll(self: &Rc<Self>, destination: Destination) {
        // The first tick precedes allocation. A later query, user scroll or
        // thread switch supersedes this jump even if the old label is alive.
        let request = self.navigation.invalidate();
        self.navigation
            .locating
            .set(matches!(destination, Destination::LocateMatch { .. }));
        let weak = Rc::downgrade(self);
        let allocated = Cell::new(false);
        self.scroll.add_tick_callback(move |scroll, _| {
            let Some(find) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let nav = &find.navigation;
            if nav.generation.get() != request {
                return glib::ControlFlow::Break;
            }
            if !allocated.replace(true) {
                return glib::ControlFlow::Continue;
            }
            let adj = scroll.vadjustment();
            nav.locating.set(false);
            nav.applying.set(true);
            match &destination {
                Destination::Bottom => {
                    adj.set_value(adj.upper() - adj.page_size());
                    nav.unread(false);
                }
                Destination::Position {
                    id,
                    offset,
                    fallback,
                } => {
                    let y = find
                        .rows
                        .borrow()
                        .iter()
                        .find(|row| row.id == *id)
                        .and_then(|row| find.top(row));
                    adj.set_value(y.map_or(*fallback, |top| top + offset));
                }
                Destination::ActiveMatch => {
                    if let Some((_, hit)) = find.active.borrow().as_ref() {
                        find.scroll_to_match(hit, &adj);
                    }
                }
                Destination::LocateMatch { id, query, ordinal } => {
                    // Closing find retires the index. Streaming may replace
                    // the label, so re-resolve the exact occurrence by ID.
                    let hit = find
                        .rows
                        .borrow()
                        .iter()
                        .find(|row| row.id == *id)
                        .and_then(|row| Hits::in_row(row, query).at(query, *ordinal));
                    if let Some(hit) = hit {
                        find.scroll_to_match(&hit, &adj);
                    }
                }
            }
            nav.applying.set(false);
            find.refresh_navigation();
            glib::ControlFlow::Break
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{update_entries, Entry, NativePreview};
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    #[test]
    fn previews_are_single_line_bounded_and_plain() {
        assert_eq!(question_preview("  一\n\t  二\r\n <i>  "), "一 二 <i>");
        assert_eq!(question_preview(" \r\n "), "（无文字）");
        assert_eq!(question_preview("a\u{202e}b"), "a�b");
        let long = question_preview(&"界".repeat(500));
        assert!(long.len() <= 120 && long.ends_with('…'));
    }

    fn settle(scroll: &gtk::ScrolledWindow) {
        let frames = Rc::new(Cell::new(0));
        let seen = frames.clone();
        scroll.add_tick_callback(move |_, _| {
            seen.set(seen.get() + 1);
            if seen.get() < 4 {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while frames.get() < 4 {
            assert!(
                Instant::now() < deadline,
                "GTK failed to allocate conversation"
            );
            if !glib::MainContext::default().iteration(false) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn repeated_hits_follow_wrapped_code_streaming_and_explicit_location() {
        use gtk::gdk::{Key, ModifierType as Mods};
        gtk::init().unwrap();
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let document = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&document)
            .vexpand(true)
            .build();
        let editor = gtk::TextView::new();
        editor.buffer().set_text("untouched draft");
        outer.append(&header);
        outer.append(&scroll);
        outer.append(&editor);
        let window = gtk::Window::builder()
            .child(&outer)
            .default_width(830)
            .default_height(370)
            .build();
        let expanded = Rc::new(RefCell::new(HashSet::new()));
        let preview: NativePreview = Rc::new(|_, _| panic!("search cannot open files"));
        let find = MessageFind::install(
            &header,
            &outer,
            &scroll,
            &document,
            &editor,
            &gtk::Stack::new(),
            expanded.clone(),
        );
        let keys = window.observe_controllers();
        let keys = (0..keys.n_items())
            .filter_map(|i| keys.item(i).and_downcast::<gtk::EventControllerKey>())
            .find(|c| c.name().as_deref() == Some("codex-message-find"))
            .unwrap();
        let key = |k: Key, mods: Mods| {
            assert!(keys.emit_by_name::<bool>("key-pressed", &[&k, &0u32, &mods]));
        };
        let apply = |entries: &[Entry]| {
            update_entries(
                &find,
                &document,
                entries,
                false,
                &expanded,
                &preview,
                std::path::Path::new("/tmp"),
            );
        };
        let row = |id, kind: &str, text: &str| Entry {
            id,
            kind: kind.into(),
            text: text.into(),
            details: String::new(),
            item_type: String::new(),
            paths: vec![],
            status: String::new(),
        };
        let code = format!("**Nee**dle 与 needle\n\n~~~rust\nlet needle = 0;\n{}let NEEDLE = 1;\n{}~~~\n\n> needle",
            "// long enough to wrap on the narrower display but not on the wider one. \n".repeat(36),
            "// padding\n".repeat(12));
        let mut entries = vec![
            row(1, "user", "问题"),
            row(2, "assistant", &code),
            Entry {
                item_type: "fileChange".into(),
                details: "needle.rs\n- needle\n+ needle".into(),
                ..row(3, "activity", "needle.rs")
            },
            row(4, "user", "新提问"),
            row(5, "assistant", "last needle"),
        ];
        let visible = |hit: &Hit| {
            let viewport = scroll.child().unwrap();
            let bounds = hit.label.compute_bounds(&viewport).unwrap();
            let line = hit.label.layout().index_to_pos(hit.range.start as i32);
            let top = bounds.y() as f64
                + f64::from(hit.label.layout_offsets().1)
                + f64::from(line.y()) / f64::from(pango::SCALE);
            let bottom = top + f64::from(line.height()) / f64::from(pango::SCALE);
            assert!(
                top >= -1.0 && bottom <= f64::from(viewport.height()) + 1.0,
                "hit {} at {top}..{bottom} outside viewport of height {}",
                hit.ordinal,
                viewport.height()
            );
        };
        let assert_active = |id, ordinal| {
            settle(&scroll);
            let active = find.active.borrow();
            let (current, hit) = active.as_ref().unwrap();
            assert_eq!((*current, hit.ordinal), (id, ordinal));
            assert!(hit.label.text()[hit.range.clone()].eq_ignore_ascii_case("needle"));
            let areas = hit
                .label
                .layout()
                .attributes()
                .unwrap()
                .attributes()
                .into_iter()
                .filter(|a| a.type_() == pango::AttrType::Background)
                .map(|a| a.start_index() as usize..a.end_index() as usize)
                .collect::<Vec<_>>();
            assert_eq!(areas, std::slice::from_ref(&hit.range));
            visible(hit);
            assert!(find.entry.focus_child().is_some());
        };
        window.present();
        apply(&entries);
        settle(&scroll);
        key(Key::f, Mods::CONTROL_MASK);
        find.entry.set_text("#1");
        assert_eq!(find.count.text(), "1 / 3 条");
        find.entry.set_text("#1 needle");
        assert_eq!(find.count.text(), "1 / 8 处");
        find.entry.set_text("needle");
        assert_eq!(find.count.text(), "1 / 9 处");
        assert_active(2, 0);
        key(Key::Return, Mods::empty());
        assert_active(2, 1);
        key(Key::Down, Mods::ALT_MASK);
        assert_active(3, 0);
        assert!(find.rows.borrow()[2].fold.as_ref().unwrap().0.is_expanded());
        key(Key::F3, Mods::empty());
        assert_active(3, 1);
        key(Key::Up, Mods::ALT_MASK);
        assert_active(2, 0);
        assert!(!find.rows.borrow()[2].fold.as_ref().unwrap().0.is_expanded());
        key(Key::End, Mods::ALT_MASK);
        assert_active(5, 0);
        key(Key::Home, Mods::ALT_MASK);
        assert_active(2, 0);
        key(Key::F3, Mods::SHIFT_MASK);
        assert_active(5, 0);
        find.scope.set_selected(2);
        key(Key::Return, Mods::SHIFT_MASK);
        assert_active(2, 4);
        key(Key::F3, Mods::SHIFT_MASK);
        assert_active(2, 3);
        assert_eq!(find.count.text(), "4 / 6 处");
        window.set_default_size(570, 370);
        assert_active(2, 3);
        entries[1].text.push_str("\n\nnew needle");
        entries.insert(0, row(99, "assistant", "earlier needle"));
        apply(&entries);
        assert_active(2, 3);
        assert_eq!(find.count.text(), "5 / 8 处");
        find.scope.set_selected(0);
        assert_active(2, 3);

        // Choose a later occurrence and leave find before a frame can move.
        // Streaming a new link recreates the label in that same frame.
        key(Key::Home, Mods::ALT_MASK);
        assert_active(99, 0);
        key(Key::Down, Mods::ALT_MASK);
        for _ in 0..3 {
            key(Key::F3, Mods::empty());
        }
        key(Key::Return, Mods::ALT_MASK);
        assert!(find.active.borrow().is_none() && !find.toggle.is_active());
        entries[2].text.push_str("\n\n[look](src/lib.rs:3)");
        entries[2].paths.push("src/lib.rs:3".into());
        apply(&entries);
        settle(&scroll);
        let query = super::super::literal("needle").unwrap().unwrap();
        let hit = Hits::in_row(&find.rows.borrow()[2], &query)
            .at(&query, 3)
            .unwrap();
        visible(&hit);
        assert!(editor.has_focus() && !find.navigation.following.get());
        assert!(expanded.borrow().is_empty());
        let buf = editor.buffer();
        assert_eq!(
            buf.text(&buf.start_iter(), &buf.end_iter(), false),
            "untouched draft"
        );
        window.close();
    }

    #[test]
    #[ignore = "requires a GTK display"]
    fn question_navigation_preserves_the_reader_across_streams_and_history() {
        gtk::init().unwrap();
        crate::block_view::install_block_css(&crate::config::Config::safe_defaults());
        let window = gtk::Window::new();
        window.add_css_class("codex-surface");
        window.set_default_size(700, 320);
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        let document = gtk::Box::new(gtk::Orientation::Vertical, 8);
        scroll.set_child(Some(&document));
        let editor = gtk::TextView::new();
        outer.append(&header);
        outer.append(&scroll);
        outer.append(&editor);
        window.set_child(Some(&outer));
        let expanded = Rc::new(RefCell::new(HashSet::new()));
        let preview: NativePreview = Rc::new(|_, _| panic!("navigation cannot open files"));
        let find = MessageFind::install(
            &header,
            &outer,
            &scroll,
            &document,
            &editor,
            &gtk::Stack::new(),
            expanded.clone(),
        );
        let nav = &find.navigation;
        let apply = |entries: &[Entry], switched| {
            if switched {
                find.reset();
            }
            update_entries(
                &find,
                &document,
                entries,
                switched,
                &expanded,
                &preview,
                std::path::Path::new("/tmp"),
            );
        };
        let row = |id, kind: &str, text: &str| Entry {
            id,
            kind: kind.into(),
            text: text.into(),
            details: String::new(),
            status: String::new(),
            item_type: String::new(),
            paths: vec![],
        };
        let mut entries = vec![
            row(1, "user", "首问"),
            row(2, "assistant", &"回复\n\n".repeat(16)),
            row(3, "user", "第二问"),
            row(4, "activity", "检查"),
            row(5, "user", "第三问"),
            row(6, "assistant", "流式回复"),
            row(0, "user", "尚未确认"),
        ];
        let adj = scroll.vadjustment();
        let bottom = || (adj.value() + adj.page_size() - adj.upper()).abs() <= 1.0;
        let assert_painted_bottom = || {
            let viewport = scroll.child().unwrap();
            let content = document.compute_bounds(&viewport).unwrap();
            let gap = content.y() + content.height() - viewport.height() as f32;
            assert!(
                bottom() && gap.abs() <= 1.0,
                "thumb at {}, painted gap {gap}",
                adj.value()
            );
        };
        let top = |id| {
            find.top(find.rows.borrow().iter().find(|row| row.id == id).unwrap())
                .unwrap()
        };
        window.present();
        editor.grab_focus();
        apply(&entries, true);
        settle(&scroll);
        assert!(
            adj.upper() > adj.page_size() && bottom(),
            "value {} page {} upper {}, follow {} generation {}",
            adj.value(),
            adj.page_size(),
            adj.upper(),
            nav.following.get(),
            nav.generation.get()
        );
        assert!(!nav.next.is_sensitive() && !nav.latest.is_sensitive());
        assert_painted_bottom();
        editor.set_height_request(108);
        settle(&scroll);
        assert_painted_bottom();
        editor.set_height_request(-1);
        settle(&scroll);
        assert_painted_bottom();
        nav.previous.emit_clicked();
        settle(&scroll);
        assert_eq!(nav.selected.get(), Some(5));
        nav.previous.emit_clicked();
        assert_eq!(nav.selected.get(), Some(3));
        nav.next.emit_clicked();
        assert_eq!(nav.selected.get(), Some(5));
        nav.previous.emit_clicked();
        nav.previous.emit_clicked();
        settle(&scroll);
        assert_eq!(nav.selected.get(), Some(1));
        assert!(!nav.previous.is_sensitive() && nav.next.is_sensitive());
        assert!((adj.value() - top(1)).abs() <= 1.0);

        adj.set_value(top(2) + 35.0);
        let offset = || adj.value() - top(2);
        entries.insert(0, row(20, "user", "更早的提问"));
        apply(&entries, false);
        settle(&scroll);
        assert!((offset() - 35.0).abs() <= 1.0);
        assert_eq!(nav.latest.label().as_deref(), Some("回到最新"));
        assert_eq!(nav.selected.get(), None);

        entries.pop();
        entries
            .last_mut()
            .unwrap()
            .text
            .push_str(&"新回复\n\n".repeat(16));
        apply(&entries, false);
        settle(&scroll);
        assert!((offset() - 35.0).abs() <= 1.0);
        assert!(nav.latest.is_sensitive() && nav.latest.has_css_class("suggested-action"));
        find.entry.set_text("第三问");
        settle(&scroll);
        assert!(!nav.previous.is_sensitive() && !nav.next.is_sensitive());
        assert!(adj.value() > top(2) + 35.0);
        editor.set_height_request(196);
        settle(&scroll);
        let viewport = scroll.child().unwrap();
        let hit = find.active.borrow().as_ref().unwrap().1.label.clone();
        let bounds = hit.compute_bounds(&viewport).unwrap();
        assert!(
            bounds.y() >= 0.0 && bounds.y() + bounds.height() <= viewport.height() as f32 + 1.0,
            "hit {bounds:?} clipped by viewport {}",
            viewport.height()
        );
        editor.set_height_request(-1);
        settle(&scroll);
        adj.set_value(top(2) + 35.0);
        editor.set_height_request(196);
        settle(&scroll);
        assert!(
            (offset() - 35.0).abs() <= 1.0,
            "resizing stole manual reading position"
        );
        editor.set_height_request(-1);
        settle(&scroll);
        entries.insert(0, row(21, "user", "又一条更早的提问"));
        apply(&entries, false);
        settle(&scroll);
        find.scope.set_selected(3);
        assert!(find.active.borrow().is_none());
        find.scope.set_selected(1);
        settle(&scroll);
        find.entry.set_text("");
        settle(&scroll);
        assert!((offset() - 35.0).abs() <= 1.0);
        let toggle = header
            .last_child()
            .and_downcast::<gtk::ToggleButton>()
            .unwrap();
        toggle.set_active(true);
        settle(&scroll);
        assert!(find.scope.grab_focus());
        find.scope.set_selected(3);
        settle(&scroll);
        assert!(find.entry.focus_child().is_some() && find.entry.text().is_empty());
        assert!(find.scope.grab_focus());
        find.scope.set_selected(1);
        find.reset();
        settle(&scroll);
        assert!(
            find.entry.focus_child().is_none(),
            "reset stole dropdown focus"
        );
        find.entry.set_text("第三问");
        settle(&scroll);
        assert!(find.entry.width() >= 100 && find.locate.width() > 0);
        assert!(find.scope.grab_focus());
        find.scope.set_selected(3);
        settle(&scroll);
        assert!(find.entry.focus_child().is_some());
        assert!(find.scope.grab_focus());
        find.scope.set_selected(1);
        settle(&scroll);
        assert!(find.entry.focus_child().is_some() && find.locate.is_sensitive());
        find.locate.emit_clicked();
        settle(&scroll);
        assert!(!toggle.is_active() && !nav.following.get());
        assert!(editor.has_focus());
        assert_eq!(nav.selected.get(), Some(5));
        assert_eq!(find.scope.selected(), 0);
        assert!((adj.value()..adj.value() + adj.page_size()).contains(&top(5)));
        // A streamed Markdown replacement between the click and GTK's next
        // allocation must keep the original message as the reading target.
        toggle.set_active(true);
        find.scope.set_selected(2);
        find.entry.set_text("流式回复");
        find.locate.emit_clicked();
        entries.last_mut().unwrap().text.push_str("继续回复");
        apply(&entries, false);
        settle(&scroll);
        assert!(nav.selected.get().is_none() && !nav.following.get());
        assert!((adj.value()..adj.value() + adj.page_size()).contains(&top(6)));
        nav.latest.emit_clicked();
        settle(&scroll);
        assert!(bottom() && !nav.latest.has_css_class("suggested-action"));

        entries.last_mut().unwrap().text.push_str("正在回复\n");
        apply(&entries, false);
        adj.set_value(top(2) + 65.0); // user scroll before GTK's queued follow
        settle(&scroll);
        assert!((offset() - 65.0).abs() <= 1.0);
        entries.last_mut().unwrap().text.push_str("继续回复\n");
        apply(&entries, false);
        settle(&scroll);
        assert!((offset() - 65.0).abs() <= 1.0 && nav.latest.has_css_class("suggested-action"));

        // Simulate the history budget evicting a tall row above the reader.
        entries.insert(0, row(22, "assistant", &"很长的旧回复\n\n".repeat(72)));
        apply(&entries, false);
        settle(&scroll);
        assert!((offset() - 65.0).abs() <= 1.0);
        let before_trim = adj.value();
        entries.remove(0);
        entries
            .last_mut()
            .unwrap()
            .text
            .push_str("裁剪后继续回复\n");
        apply(&entries, false);
        settle(&scroll);
        assert!(before_trim > adj.upper() - adj.page_size());
        assert!((offset() - 65.0).abs() <= 1.0 && !nav.following.get());

        find.entry.set_text("流式回复");
        settle(&scroll);
        adj.set_value(top(2) + 84.0);
        entries.last_mut().unwrap().text.push_str("更新命中消息\n");
        apply(&entries, false);
        settle(&scroll);
        assert!((offset() - 84.0).abs() <= 1.0);
        find.entry.set_text("");
        settle(&scroll);
        assert!((offset() - 65.0).abs() <= 1.0);

        nav.previous.emit_clicked();
        apply(&entries, true);
        settle(&scroll);
        assert!(bottom() && !nav.latest.is_sensitive());
        assert_eq!(nav.selected.get(), None);
        assert!(editor.has_focus());

        // A directory choice takes precedence over the pending search
        // restoration. Numeric IDs differ from the loaded question order.
        toggle.set_active(true);
        find.entry.set_text("第三问");
        entries.push(row(0, "user", "尚未确认"));
        apply(&entries, false);
        assert_eq!(nav.directory.label().as_deref(), Some("提问目录 5"));
        nav.directory.popup();
        settle(&scroll);
        let first = nav.questions.row_at_index(0).unwrap();
        let title = first.child().and_downcast::<gtk::Label>().unwrap();
        assert_eq!(title.text(), "1.  又一条更早的提问");
        assert!(
            title.width() >= 280 && !title.layout().is_ellipsized(),
            "preview width {}",
            title.width()
        );
        assert!(nav.questions.row_at_index(5).is_none());
        entries.pop();
        entries.last_mut().unwrap().text.push_str("继续回复");
        apply(&entries, false);
        settle(&scroll);
        assert_eq!(nav.questions.row_at_index(0).as_ref(), Some(&first));
        nav.questions.emit_by_name::<()>("row-activated", &[&first]);
        settle(&scroll);
        assert!(find.query.borrow().is_none());
        assert_eq!(nav.selected.get(), Some(21));
        assert!((adj.value() - top(21)).abs() <= 1.0);
        nav.directory.popup();
        settle(&scroll);
        assert_eq!(nav.questions.selected_row().unwrap().index(), 0);
        let stale = nav.questions.row_at_index(1).unwrap();
        entries.insert(0, row(90, "user", "新一页"));
        apply(&entries, false);
        settle(&scroll);
        assert_eq!(nav.questions.selected_row().unwrap().index(), 1);
        nav.questions.emit_by_name::<()>("row-activated", &[&stale]);
        assert_eq!(nav.selected.get(), Some(21));
        apply(&[], true);
        assert!(!nav.directory.is_active() && !nav.directory.is_sensitive());
        assert!(nav.questions.first_child().is_none());
        let many: Vec<_> = (1..=25).map(|id| row(id, "user", "重复提问")).collect();
        apply(&many, true);
        settle(&scroll);
        assert_painted_bottom();
        nav.previous.emit_clicked();
        settle(&scroll);
        nav.directory.popup();
        settle(&scroll);
        let current = nav.questions.selected_row().unwrap();
        assert_eq!(current.index(), 24);
        let popup = nav.directory.popover().unwrap();
        // The native viewport can animate the transition to the active row.
        let deadline = Instant::now() + Duration::from_secs(2);
        while current.compute_bounds(&popup).unwrap().y() + current.height() as f32
            > popup.height() as f32
        {
            assert!(
                Instant::now() < deadline,
                "selected question still off-screen"
            );
            settle(&scroll);
        }
        window.close();
    }
}
