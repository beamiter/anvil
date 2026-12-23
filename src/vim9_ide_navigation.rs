//! Native navigation for the Vim workbench. Text input stays in GTK; actual
//! buffer changes, cursor movement and modified-buffer decisions belong to Vim.

use super::*;
use jterm_core::vim9::{
    parse_vim9_location as parse_position, vim9_palette_matches, vim9_palette_query,
    Vim9FileAction, Vim9PaletteCommand, Vim9ProjectFile, Vim9ProjectIndex, Vim9QuickOpenQuery,
    Vim9SimpleQuery, Vim9Snapshot, Vim9WorkbenchAction,
};
use std::sync::Arc;

fn plain_key(modifiers: gdk::ModifierType) -> bool {
    !modifiers.intersects(
        gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::HYPER_MASK
            | gdk::ModifierType::META_MASK,
    )
}

pub(super) fn native_text_has_focus(window: &adw::ApplicationWindow) -> bool {
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(window) else {
        return false;
    };
    // Entry/SearchEntry usually delegate keyboard focus to an internal GtkText.
    // Checking the Editable interface includes that delegate, without treating
    // the read-only output panel or file lists as text-entry fields.
    focus.is::<gtk::Editable>()
        || focus.ancestor(gtk::Entry::static_type()).is_some()
        || focus.ancestor(gtk::SearchEntry::static_type()).is_some()
}

/// libadwaita 1.5 can lose close() while its first two map frames open a sheet.
/// Keep the explicit dismissal pending until `closed`, using frame callbacks
/// rather than delaying input or requiring a newer system libadwaita.
pub(super) fn close_dialog(dialog: &impl IsA<adw::Dialog>) {
    let dialog: &adw::Dialog = dialog.as_ref();
    let closed = Rc::new(Cell::new(false));
    let observed = closed.clone();
    dialog.connect_closed(move |_| observed.set(true));
    dialog.close();
    if closed.get() {
        return;
    }
    dialog.add_tick_callback(move |dialog, _| {
        if closed.get() || !dialog.is_mapped() {
            return glib::ControlFlow::Break;
        }
        dialog.close();
        if closed.get() {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

const EDITOR_DIALOG_NAME: &str = "vim9-native-navigation-dialog";

pub(super) fn owns_dialog(dialog: &adw::Dialog) -> bool {
    dialog.widget_name() == EDITOR_DIALOG_NAME
}

pub(super) fn go_to_line(
    window: &adw::ApplicationWindow,
    session: &Vim9Session,
    editor: &super::EditorTerminal,
    message: &gtk::Label,
) {
    let dialog = adw::AlertDialog::new(Some("Go to line"), Some("Enter line or line:column"));
    dialog.set_widget_name(EDITOR_DIALOG_NAME);
    dialog.add_responses(&[("cancel", "Cancel"), ("go", "Go")]);
    dialog.set_default_response(Some("go"));
    dialog.set_close_response("cancel");
    dialog.set_response_appearance("go", adw::ResponseAppearance::Suggested);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Line or line:column"));
    entry.set_text(&session.snapshot().line.max(1).to_string());
    entry.select_region(0, -1);
    entry.set_activates_default(true);
    let error = label("");
    error.set_wrap(true);
    error.add_css_class("error");
    content.append(&entry);
    content.append(&error);
    dialog.set_extra_child(Some(&content));
    dialog.set_focus(Some(&entry));
    let weak = dialog.downgrade();
    entry.connect_changed(move |entry| {
        let valid = parse_position(&entry.text());
        error.set_label(valid.as_ref().err().copied().unwrap_or(""));
        if let Some(dialog) = weak.upgrade() {
            dialog.set_response_enabled("go", valid.is_ok());
        }
    });
    let session = session.clone();
    let editor = editor.clone();
    let message = message.clone();
    let closing_dialog = dialog.clone();
    dialog.choose(Some(window), None::<&gio::Cancellable>, move |response| {
        close_dialog(&closing_dialog);
        if response == "go" {
            if let Ok((line, column)) = parse_position(&entry.text()) {
                dispatch(
                    &session,
                    Vim9Command::Goto { line, column },
                    &message,
                    &editor,
                );
            }
        }
        editor.grab_focus();
    });
}

/// Escape in a native field returns to Vim without consuming Vim's own Escape.
pub(super) fn editor_escape(widget: &impl IsA<gtk::Widget>, editor: &super::EditorTerminal) {
    let keys = gtk::EventControllerKey::new();
    keys.set_name(Some("vim9-native-field-escape"));
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let editor = editor.clone();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if key == gdk::Key::Escape && plain_key(modifiers) {
            editor.grab_focus();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    widget.add_controller(keys);
}

fn paged_list_index(current: Option<i32>, count: i32, delta: i32) -> i32 {
    current.map_or(0, |index| {
        index.saturating_add(delta).clamp(0, (count - 1).max(0))
    })
}

// GTK 4.14 can leave a dangling sequence iterator in a retained row after
// removal. Check its parent before calling index(), even when the Rust
// wrapper is still alive. A callback must refer to this exact list and row.
pub(super) fn live_row_index(list: &gtk::ListBox, row: &gtk::ListBoxRow) -> Option<i32> {
    if row.parent().as_ref() != Some(list.upcast_ref::<gtk::Widget>()) {
        return None;
    }
    let index = row.index();
    (index >= 0 && list.row_at_index(index).as_ref() == Some(row)).then_some(index)
}

fn clear_results(list: &gtk::ListBox) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
}

/// Keep typing in the search entry while navigating the selected native row.
pub(super) fn list_navigation(entry: &gtk::SearchEntry, list: &gtk::ListBox) {
    list_navigation_with_sync(entry, list, || {});
}

fn list_navigation_with_sync(
    entry: &gtk::SearchEntry,
    list: &gtk::ListBox,
    before_move: impl Fn() + 'static,
) {
    let keys = gtk::EventControllerKey::new();
    keys.set_name(Some("vim9-native-list-navigation"));
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let list = list.clone();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        if !plain_key(modifiers) {
            return glib::Propagation::Proceed;
        }
        let (direction, by_page) = match key {
            gdk::Key::Down => (1, false),
            gdk::Key::Up => (-1, false),
            gdk::Key::Page_Down => (1, true),
            gdk::Key::Page_Up => (-1, true),
            _ => return glib::Propagation::Proceed,
        };
        before_move();
        let scroll = list
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_then(|widget| widget.downcast::<gtk::ScrolledWindow>().ok());
        let current = list.selected_row();
        let height = current.as_ref().map(|row| row.height()).unwrap_or(1).max(1);
        let page = scroll
            .as_ref()
            .map(|scroll| (scroll.vadjustment().page_size() / f64::from(height)).floor() as i32)
            .unwrap_or(1)
            .max(1);
        let delta = if by_page { direction * page } else { direction };
        let mut count = 0;
        while list.row_at_index(count).is_some() {
            count += 1;
        }
        let next = paged_list_index(current.as_ref().map(|row| row.index()), count, delta);
        if let Some(row) = list.row_at_index(next) {
            list.select_row(Some(&row));
            if let Some(scroll) = scroll {
                if let Some(bounds) = row.compute_bounds(&list) {
                    let adjustment = scroll.vadjustment();
                    let top = f64::from(bounds.y());
                    let bottom = top + f64::from(bounds.height());
                    if top < adjustment.value() {
                        adjustment.set_value(top);
                    } else if bottom > adjustment.value() + adjustment.page_size() {
                        adjustment.set_value(bottom - adjustment.page_size());
                    }
                }
            }
        }
        glib::Propagation::Stop
    });
    entry.add_controller(keys);
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum QuickOpenTarget {
    File {
        file: Option<Vim9ProjectFile>,
        query: Vim9QuickOpenQuery,
    },
    Command(Vim9PaletteCommand, QuickSource),
    Simple(Vim9SimpleQuery),
}

impl QuickOpenTarget {
    fn same_item(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Command(a, _), Self::Command(b, _)) => a == b,
            (Self::Simple(a), Self::Simple(b)) => a == b,
            (Self::File { file: a, .. }, Self::File { file: b, .. }) => {
                a.as_ref().map(|file| &file.path) == b.as_ref().map(|file| &file.path)
            }
            _ => false,
        }
    }

    fn command(&self, snapshot: &Vim9Snapshot) -> Result<Vim9Command, &'static str> {
        match self {
            Self::File { file, query } => query.command(file.as_ref()),
            Self::Command(command, source) => source.command(*command, snapshot),
            Self::Simple(query) => query.command(snapshot),
        }
    }
}

// Bind Simple buttons and palette rows to the source the user saw. In
// particular, moving the cursor must not run a different nearest test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuickSource {
    debug_epoch: u64,
    window: i64,
    buffer: i64,
    changedtick: u64,
    line: u64,
    column: u64,
}

impl QuickSource {
    fn at(editor: &Vim9Snapshot) -> Self {
        Self {
            debug_epoch: editor.workbench.debug_epoch,
            window: editor.window,
            buffer: editor.buffer,
            changedtick: editor.changedtick,
            line: editor.line,
            column: editor.column,
        }
    }

    fn unavailable_reason(
        self,
        command: Vim9PaletteCommand,
        editor: &Vim9Snapshot,
    ) -> Option<&'static str> {
        if matches!(command, Vim9PaletteCommand::Workbench(_)) && self != Self::at(editor) {
            return Some("Vim source changed. Edit the query or reopen Quick Open.");
        }
        command.unavailable_reason(editor)
    }

    fn command(
        self,
        command: Vim9PaletteCommand,
        editor: &Vim9Snapshot,
    ) -> Result<Vim9Command, &'static str> {
        if let Some(reason) = self.unavailable_reason(command, editor) {
            return Err(reason);
        }
        command.command(editor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuickAction {
    action: Vim9WorkbenchAction,
    source: QuickSource,
}

impl QuickAction {
    fn available(query: &str, editor: &Vim9Snapshot) -> Vec<(Self, &'static str)> {
        if !query.is_empty() {
            return Vec::new();
        }
        let source = QuickSource::at(editor);
        Vim9WorkbenchAction::QUICK_ACTIONS
            .into_iter()
            .filter(|(action, _)| {
                Vim9PaletteCommand::Workbench(*action)
                    .unavailable_reason(editor)
                    .is_none()
            })
            .map(|(action, label)| (Self { action, source }, label))
            .collect()
    }

    fn command(self, editor: &Vim9Snapshot) -> Result<Vim9Command, &'static str> {
        self.source
            .command(Vim9PaletteCommand::Workbench(self.action), editor)
    }
}

// A wrapping FlowBox can report a minimum height larger than the
// dialog while its rows disappear during search. Give each button row one
// line, with horizontal scrolling for narrow windows and large UI fonts.
fn picker_button_bar(content: &gtk::Box) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    bar.set_visible(false);
    let viewport = gtk::ScrolledWindow::new();
    viewport.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    viewport.set_propagate_natural_height(true);
    viewport.set_margin_start(12);
    viewport.set_margin_end(12);
    viewport.set_child(Some(&bar));
    bar.bind_property("visible", &viewport, "visible")
        .sync_create()
        .build();
    content.append(&viewport);
    bar
}

pub(super) struct QuickOpen {
    index: Rc<RefCell<Vim9ProjectIndex>>,
    dialog: adw::Dialog,
    title: adw::WindowTitle,
    refresh: gtk::Button,
    help: gtk::Label,
    query: gtk::SearchEntry,
    action_bar: gtk::Box,
    quick_actions: RefCell<Vec<(QuickAction, &'static str)>>,
    section_filters: gtk::Box,
    section_buttons: RefCell<Vec<(String, gtk::Button)>>,
    section_detail: gtk::Label,
    list: gtk::ListBox,
    feedback: gtk::Label,
    targets: RefCell<Vec<QuickOpenTarget>>,
    parsed_query: RefCell<Result<Vim9QuickOpenQuery, &'static str>>,
    last_files: RefCell<Option<Arc<Vec<Vim9ProjectFile>>>>,
    last_commands: RefCell<Vec<(Vim9PaletteCommand, Option<&'static str>)>>,
    last_query: RefCell<String>,
    activation_error: RefCell<Option<(String, String)>>,
    refreshing_rows: Cell<bool>,
    dismissing: Cell<bool>,
    closed: Cell<bool>,
    session: Vim9Session,
    editor: super::EditorTerminal,
    message: gtk::Label,
}

impl QuickOpen {
    pub(super) fn show(
        window: &adw::ApplicationWindow,
        index: Rc<RefCell<Vim9ProjectIndex>>,
        session: &Vim9Session,
        editor: &super::EditorTerminal,
        message: &gtk::Label,
        editor_settings: Option<&gtk::MenuButton>,
        chrome_scope: &str,
    ) {
        let dialog = adw::Dialog::new();
        dialog.set_widget_name(EDITOR_DIALOG_NAME);
        dialog.set_title("Quick open project file");
        dialog.set_content_width(620);
        dialog.set_content_height(480);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 8);
        // A dialog lives outside the editor overlay. Carry the session's
        // palette here without styling other editors or system dialogs.
        content.add_css_class(chrome_scope);
        content.add_css_class("vim9-picker");
        let header = adw::HeaderBar::new();
        let title = adw::WindowTitle::new("Quick open", "Project files");
        header.set_title_widget(Some(&title));
        let refresh = button("view-refresh-symbolic", "Refresh project file index");
        header.pack_start(&refresh);
        if let Some(menu) = editor_settings {
            // The editor owns this menu and its settings across dialog lifetimes.
            header.pack_end(menu);
            let menu = menu.clone();
            let header = header.downgrade();
            dialog.connect_closed(move |_| {
                if let Some(header) = header.upgrade() {
                    header.remove(&menu);
                }
            });
        }
        content.append(&header);
        let query = gtk::SearchEntry::new();
        query.set_search_delay(60);
        query.set_margin_start(12);
        query.set_margin_end(12);
        content.append(&query);
        let action_bar = picker_button_bar(&content);
        let section_filters = picker_button_bar(&content);
        let section_detail = label("");
        section_detail.set_wrap(true);
        section_detail.add_css_class("caption");
        section_detail.set_margin_start(12);
        section_detail.set_margin_end(12);
        section_detail.set_visible(false);
        content.append(&section_detail);
        let feedback = label("Indexing project files…");
        feedback.set_margin_start(12);
        feedback.set_margin_end(12);
        feedback.add_css_class("caption");
        feedback.set_wrap(true);
        content.append(&feedback);
        let list = gtk::ListBox::new();
        list.set_selection_mode(gtk::SelectionMode::Single);
        list.add_css_class("navigation-sidebar");
        content.append(&scroll(&list));
        let help = label("↑ ↓ select · Enter open · Escape return to Vim · > commands");
        help.add_css_class("caption");
        help.set_margin_start(12);
        help.set_margin_bottom(12);
        content.append(&help);
        dialog.set_child(Some(&content));
        let this = Rc::new(Self {
            index,
            dialog,
            title,
            refresh,
            help,
            query,
            action_bar,
            quick_actions: RefCell::new(Vec::new()),
            section_filters,
            section_buttons: RefCell::new(Vec::new()),
            section_detail,
            list,
            feedback,
            targets: RefCell::new(Vec::new()),
            parsed_query: RefCell::new(Err("Enter a file or :line[:column].")),
            last_files: RefCell::new(None),
            last_commands: RefCell::new(Vec::new()),
            last_query: RefCell::new(String::new()),
            activation_error: RefCell::new(None),
            refreshing_rows: Cell::new(false),
            dismissing: Cell::new(false),
            closed: Cell::new(false),
            session: session.clone(),
            editor: editor.clone(),
            message: message.clone(),
        });
        let weak = Rc::downgrade(&this);
        list_navigation_with_sync(&this.query, &this.list, move || {
            // An arrow can arrive before SearchEntry's debounced update.
            // Move within the new results, just as Enter would activate them.
            if let Some(this) = weak.upgrade() {
                if this.last_query.borrow().as_str() != this.query.text().as_str() {
                    this.sync();
                }
            }
        });
        let weak = Rc::downgrade(&this);
        this.query.connect_search_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.sync();
            }
        });
        let preview_keys = gtk::EventControllerKey::new();
        preview_keys.set_name(Some("vim9-preview-selection"));
        preview_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&this);
        preview_keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(this) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                && plain_key(modifiers - gdk::ModifierType::CONTROL_MASK)
                && this.query.text().starts_with('[')
            {
                if let Some(action) = key.to_unicode().and_then(Vim9FileAction::from_key) {
                    // Keep the displayed row. Refreshing here could retarget a stale action.
                    if let Some(QuickOpenTarget::Simple(item)) = this.selected_target() {
                        if item
                            .file_actions(&this.session.snapshot())
                            .contains(&action)
                        {
                            this.file_action(&item, action);
                            return glib::Propagation::Stop;
                        }
                    }
                }
            }
            if !matches!(key, gdk::Key::Return | gdk::Key::KP_Enter)
                || !modifiers.contains(gdk::ModifierType::CONTROL_MASK)
                || !plain_key(modifiers - gdk::ModifierType::CONTROL_MASK)
                || !this.query.text().starts_with(['[', '@'])
            {
                return glib::Propagation::Proceed;
            }
            this.sync();
            if let Some(QuickOpenTarget::Simple(item)) = this.selected_target() {
                this.preview(&item);
            }
            // A missing or stale preview must not turn Ctrl+Enter into a jump.
            glib::Propagation::Stop
        });
        this.query.add_controller(preview_keys);
        let weak = Rc::downgrade(&this);
        this.query.connect_activate(move |_| {
            if let Some(this) = weak.upgrade() {
                // Enter can precede SearchEntry's debounced change signal.
                this.sync();
                if let Some(target) = this.selected_target() {
                    this.activate(&target);
                }
            }
        });
        let weak = Rc::downgrade(&this);
        this.query.connect_stop_search(move |_| {
            if let Some(this) = weak.upgrade() {
                this.dismiss();
            }
        });
        let weak = Rc::downgrade(&this);
        this.list.connect_row_selected(move |_, _| {
            if let Some(this) = weak.upgrade() {
                if !this.refreshing_rows.get() {
                    this.activation_error.borrow_mut().take();
                    if let Some(QuickOpenTarget::Simple(item)) = this.selected_target() {
                        this.simple_feedback(&item, &this.session.snapshot());
                    }
                }
            }
        });
        let weak = Rc::downgrade(&this);
        this.list.connect_row_activated(move |list, row| {
            if let Some(this) = weak.upgrade() {
                // Capture the displayed identity before sync can remove the row.
                let Some(index) = live_row_index(list, row) else {
                    return;
                };
                let target = this.targets.borrow().get(index as usize).cloned();
                let shown_query = this.last_query.borrow().clone();
                this.sync();
                if shown_query == this.query.text().as_str() {
                    if let Some(target) = target {
                        this.activate(&target);
                    }
                }
            }
        });
        let weak = Rc::downgrade(&this);
        this.refresh.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                *this.index.borrow_mut() = Vim9ProjectIndex::start(this.session.root());
                this.sync();
            }
        });
        let weak = Rc::downgrade(&this);
        this.dialog.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.closed.set(true);
                this.editor.grab_focus();
            }
        });
        this.dialog.set_focus(Some(&this.query));
        this.dialog.present(Some(window));
        this.query.grab_focus();
        this.sync();
        let weak_window = window.downgrade();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if this.closed.get()
                || weak_window
                    .upgrade()
                    .is_none_or(|window| !window.is_visible())
            {
                return glib::ControlFlow::Break;
            }
            this.sync();
            glib::ControlFlow::Continue
        });
    }

    fn sync(self: &Rc<Self>) {
        if self.dismissing.get() || self.closed.get() {
            return;
        }
        let query = self.query.text().to_string();
        if *self.last_query.borrow() != query {
            self.activation_error.borrow_mut().take();
        }
        let editor = self.session.snapshot();
        self.sync_hints(&editor);
        self.sync_quick_actions(&query, &editor);
        self.sync_sections(&query, &editor);
        let kind = if let Some(command_query) = vim9_palette_query(&query) {
            self.sync_commands(&query, command_query, &editor);
            "Commands"
        } else if self.sync_simple(&query, &editor) {
            "Vim"
        } else {
            self.sync_files(&query, &editor);
            "Project files"
        };
        // Plugin context refreshes independently of the query and file index.
        // Keep it inside the transient picker when persistent chrome is off.
        let context = editor.workbench.status_text();
        self.title.set_subtitle(&if context.is_empty() {
            kind.to_owned()
        } else {
            format!("{kind} · {}", visible(&context))
        });
    }

    fn sync_hints(&self, editor: &Vim9Snapshot) {
        let prompt = quick_open_prompt(editor);
        if self.query.placeholder_text().as_deref() != Some(prompt) {
            self.query.set_placeholder_text(Some(prompt));
        }
        // Test actions can appear and disappear independently of the prefixes.
        let help = quick_open_help(editor);
        if self.query.tooltip_text().as_deref() != help.as_deref() {
            self.query.set_tooltip_text(help.as_deref());
        }
    }

    fn sync_quick_actions(self: &Rc<Self>, query: &str, editor: &Vim9Snapshot) {
        let actions = QuickAction::available(query, editor);
        if *self.quick_actions.borrow() == actions {
            return;
        }
        while let Some(child) = self.action_bar.first_child() {
            self.action_bar.remove(&child);
        }
        for &(item, label) in &actions {
            let button = gtk::Button::with_label(label);
            button.set_widget_name(&format!("vim9-action-{}", item.action.capability()));
            button.set_tooltip_text(Some(item.action.title()));
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |button| {
                let Some(this) = weak.upgrade() else { return };
                // The debounced search signal may still be pending. A detached
                // button from a previous query or source must also stay inert.
                if this.closed.get()
                    || this.dismissing.get()
                    || !this.query.text().is_empty()
                    || !button.is_ancestor(&this.action_bar)
                {
                    return;
                }
                this.dispatch(item.command(&this.session.snapshot()));
            });
            button.set_hexpand(true);
            self.action_bar.append(&button);
        }
        self.action_bar.set_visible(!actions.is_empty());
        *self.quick_actions.borrow_mut() = actions;
    }

    fn sync_sections(&self, query: &str, editor: &Vim9Snapshot) {
        let sections = editor.workbench.sections();
        let mut buttons = self.section_buttons.borrow_mut();
        if buttons.len() != sections.len()
            || buttons
                .iter()
                .zip(&sections)
                .any(|((query, _), section)| query != section.query)
        {
            while let Some(child) = self.section_filters.first_child() {
                self.section_filters.remove(&child);
            }
            buttons.clear();
            for section in &sections {
                let button = gtk::Button::with_label(section.title);
                button.set_widget_name(&format!(
                    "vim9-section-{}",
                    section.title.to_ascii_lowercase()
                ));
                let query = self.query.clone();
                let filter = section.query.to_owned();
                button.connect_clicked(move |_| {
                    // This only chooses a filter. Enter or an explicit result
                    // click still resolves against the live editor snapshot.
                    query.set_text(&filter);
                    query.grab_focus();
                });
                button.set_hexpand(true);
                self.section_filters.append(&button);
                buttons.push((section.query.to_owned(), button));
            }
        }
        let mut detail = None;
        for ((_, button), section) in buttons.iter().zip(&sections) {
            button.set_tooltip_text(Some(&visible(&section.summary)));
            let active = section.matches_query(query);
            if active {
                button.add_css_class("suggested-action");
                detail = Some(format!("{} · {}", section.title, visible(&section.summary)));
            } else {
                button.remove_css_class("suggested-action");
            }
        }
        self.section_filters
            .set_visible(!sections.is_empty() && !query.starts_with(['[', '@']));
        self.section_detail.set_visible(detail.is_some());
        self.section_detail
            .set_label(detail.as_deref().unwrap_or(""));
    }

    fn sync_commands(self: &Rc<Self>, query: &str, command_query: &str, editor: &Vim9Snapshot) {
        // Availability refreshes, including Enter's synchronous refresh, must
        // not bind the same query to a different source.
        let query_changed = *self.last_query.borrow() != query;
        let source = match self.targets.borrow().first() {
            Some(QuickOpenTarget::Command(_, source)) if !query_changed => *source,
            _ => QuickSource::at(editor),
        };
        // The bounded command catalog already exceeds the file result limit.
        let commands = vim9_palette_matches(command_query, usize::MAX)
            .into_iter()
            .map(|command| (command, source.unavailable_reason(command, editor)))
            .collect::<Vec<_>>();
        // Availability can change while the query and file-index Arc stay
        // fixed: the bridge, jobs, jump history and language server are live.
        if query_changed || *self.last_commands.borrow() != commands {
            self.replace_rows(
                commands
                    .iter()
                    .map(|(command, _)| QuickOpenTarget::Command(*command, source))
                    .collect(),
                editor,
            );
            *self.last_commands.borrow_mut() = commands;
            *self.last_query.borrow_mut() = query.to_owned();
            self.dialog.set_title("Quick open command");
            self.refresh.set_visible(false);
            self.help
                .set_label("↑ ↓ select · Enter run · Escape return to Vim");
        }
        let count = self.targets.borrow().len();
        self.set_feedback(
            if count == 0 {
                "No matching commands · Edit the text after >".into()
            } else {
                format!("{count} commands · Enter to run")
            },
            false,
        );
    }

    fn sync_simple(self: &Rc<Self>, query: &str, editor: &Vim9Snapshot) -> bool {
        // Polls and Enter both call sync(). Only a change in the user's input
        // may bind a new source or turn a Simple query into a filename.
        if *self.last_query.borrow() != query {
            let Some(item) = Vim9SimpleQuery::parse(query, editor) else {
                return false;
            };
            // Keep these rows, including their original Vim destinations,
            // until the user edits the query. Re-ranking on a poll could turn
            // Enter on a removed result into a jump to a different buffer.
            let rows = item.rows(editor, 9);
            if rows.len() > 1 {
                let scope = match query.as_bytes().first() {
                    Some(b'&') => "Quickfix results",
                    Some(b'[') => "File inspector",
                    Some(b'@') => "Document symbols",
                    Some(b'=') => "Problems in this file",
                    Some(b'%') => "Open buffers",
                    _ => "Quick Open",
                };
                self.help.set_label(&format!(
                    "{scope} · ↑ ↓ select · Enter open · Escape return to Vim"
                ));
            } else {
                self.help
                    .set_label("Enter open · Escape return to Vim · ./ for a literal filename");
            }
            self.replace_rows(
                rows.into_iter().map(QuickOpenTarget::Simple).collect(),
                editor,
            );
            *self.last_query.borrow_mut() = query.to_owned();
            self.dialog.set_title("Quick open in Vim");
            self.refresh.set_visible(false);
        }
        let targets = self.targets.borrow();
        let index = self
            .list
            .selected_row()
            .map_or(0, |row| row.index() as usize);
        let Some(QuickOpenTarget::Simple(item)) = targets.get(index) else {
            return false;
        };
        self.simple_feedback(item, editor);
        true
    }

    fn simple_feedback(&self, item: &Vim9SimpleQuery, editor: &Vim9Snapshot) {
        let hint = if item.peek(editor).is_some() {
            "Enter to jump · Ctrl+Enter for source preview and actions"
        } else if item.is_direct() {
            "Enter to jump · Last row opens the full picker in Vim"
        } else {
            "Continue this search in Vim"
        };
        let reason = item.unavailable_reason(editor);
        self.set_feedback(reason.unwrap_or(hint).into(), reason.is_some());
    }

    fn sync_files(self: &Rc<Self>, query: &str, editor: &Vim9Snapshot) {
        let snapshot = self.index.borrow().snapshot();
        let changed = self
            .last_files
            .borrow()
            .as_ref()
            .is_none_or(|old| !Arc::ptr_eq(old, &snapshot.files))
            || *self.last_query.borrow() != query;
        if changed {
            let parsed = snapshot.quick_open_query(query);
            let targets = parsed.as_ref().map_or_else(
                |_| Vec::new(),
                |query| {
                    if query.current_buffer {
                        vec![QuickOpenTarget::File {
                            file: None,
                            query: query.clone(),
                        }]
                    } else {
                        snapshot
                            .matches(&query.file_query, 100)
                            .into_iter()
                            .map(|file| QuickOpenTarget::File {
                                file: Some(file),
                                query: query.clone(),
                            })
                            .collect()
                    }
                },
            );
            self.replace_rows(targets, editor);
            *self.last_files.borrow_mut() = Some(snapshot.files.clone());
            *self.last_query.borrow_mut() = query.to_owned();
            *self.parsed_query.borrow_mut() = parsed;
            self.dialog.set_title("Quick open project file");
            self.refresh.set_visible(true);
            self.help
                .set_label("↑ ↓ select · Enter open · Escape return to Vim · > commands");
        }
        let parsed = self.parsed_query.borrow();
        let feedback = if let Err(error) = parsed.as_ref() {
            (*error).into()
        } else if let Some(query) = parsed.as_ref().ok().filter(|query| query.current_buffer) {
            format!("Current buffer · {} · Enter to go", destination(query))
        } else if let Some(error) = &snapshot.error {
            format!("Index error: {} · Refresh to retry.", visible(error))
        } else if snapshot.scanning {
            "Indexing project files…".into()
        } else if self.targets.borrow().is_empty() {
            format!("No matching files · {} indexed", snapshot.files.len())
        } else {
            format!(
                "{} shown · {} indexed{}{}",
                self.targets.borrow().len(),
                snapshot.files.len(),
                if snapshot.truncated {
                    " · index limit reached"
                } else {
                    ""
                },
                parsed
                    .as_ref()
                    .ok()
                    .filter(|query| query.location.is_some())
                    .map_or_else(String::new, |query| format!(" · {}", destination(query))),
            )
        };
        self.set_feedback(feedback, parsed.is_err());
    }

    fn selected_target(&self) -> Option<QuickOpenTarget> {
        let index = usize::try_from(self.list.selected_row()?.index()).ok()?;
        self.targets.borrow().get(index).cloned()
    }

    fn replace_rows(self: &Rc<Self>, targets: Vec<QuickOpenTarget>, editor: &Vim9Snapshot) {
        let selected = self.selected_target();
        // Availability refreshes replace GTK rows without changing user intent.
        // Preserve a rejected action's feedback until the query or selection changes.
        self.refreshing_rows.set(true);
        clear_results(&self.list);
        let mut selected_index = 0;
        for (index, target) in targets.iter().enumerate() {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 3);
            row.set_margin_start(12);
            row.set_margin_end(12);
            row.set_margin_top(7);
            row.set_margin_bottom(7);
            match target {
                QuickOpenTarget::File {
                    file: Some(file), ..
                } => {
                    row.append(&label(&visible(&file.relative)));
                    row.set_tooltip_text(Some(&visible(&file.path.display().to_string())));
                }
                QuickOpenTarget::File { query, .. } => {
                    row.append(&label(&format!(
                        "Go to {} · Current buffer",
                        destination(query)
                    )));
                }
                QuickOpenTarget::Simple(item) => {
                    let title = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    title.append(&gtk::Image::from_icon_name(if item.is_direct() {
                        "go-jump-symbolic"
                    } else {
                        "system-search-symbolic"
                    }));
                    let text = visible(&item.title());
                    let name = label(&text);
                    name.set_hexpand(true);
                    title.append(&name);
                    if item.peek(editor).is_some() {
                        let preview = gtk::Button::with_label("Preview");
                        preview.add_css_class("flat");
                        preview.add_css_class("caption");
                        preview.set_tooltip_text(Some("Preview source and actions (Ctrl+Enter)"));
                        preview.set_focus_on_click(false);
                        let weak = Rc::downgrade(self);
                        let item = item.clone();
                        preview.connect_clicked(move |button| {
                            if let Some(this) = weak.upgrade() {
                                if button.is_ancestor(&this.list) {
                                    this.preview(&item);
                                }
                            }
                        });
                        title.append(&preview);
                    }
                    if !item.is_direct() && targets.len() > 1 {
                        let picker = label("Search in Vim");
                        picker.add_css_class("dim-label");
                        title.append(&picker);
                    }
                    row.set_tooltip_text(Some(&text));
                    row.append(&title);
                    let actions = item.file_actions(editor);
                    if !actions.is_empty() {
                        let buttons = gtk::FlowBox::new();
                        buttons.set_selection_mode(gtk::SelectionMode::None);
                        buttons.set_column_spacing(4);
                        buttons.set_row_spacing(2);
                        buttons.set_max_children_per_line(4);
                        for action in actions {
                            let caption = format!(
                                "{} · Ctrl+{}",
                                action.label(),
                                action.key().to_ascii_uppercase()
                            );
                            let button = gtk::Button::with_label(&caption);
                            button.add_css_class("flat");
                            button.add_css_class("caption");
                            button.set_focus_on_click(false);
                            let weak = Rc::downgrade(self);
                            let item = item.clone();
                            button.connect_clicked(move |button| {
                                if let Some(this) = weak.upgrade() {
                                    if button.is_ancestor(&this.list) {
                                        this.file_action(&item, action);
                                    }
                                }
                            });
                            buttons.insert(&button, -1);
                        }
                        row.append(&buttons);
                    }
                }
                QuickOpenTarget::Command(command, source) => {
                    let title = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                    let name = label(command.title());
                    name.set_hexpand(true);
                    title.append(&name);
                    if !command.shortcut().is_empty() {
                        let shortcut = label(command.shortcut());
                        shortcut.add_css_class("dim-label");
                        title.append(&shortcut);
                    }
                    row.append(&title);
                    if let Some(reason) = source.unavailable_reason(*command, editor) {
                        // Keep this row selectable so Enter can explain why
                        // it cannot run, without closing the picker.
                        name.add_css_class("dim-label");
                        let reason = label(reason);
                        reason.set_wrap(true);
                        reason.add_css_class("caption");
                        reason.add_css_class("dim-label");
                        row.append(&reason);
                    }
                }
            }
            self.list.append(&row);
            if selected.as_ref().is_some_and(|old| old.same_item(target)) {
                selected_index = index as i32;
            }
        }
        *self.targets.borrow_mut() = targets;
        self.list
            .select_row(self.list.row_at_index(selected_index).as_ref());
        self.refreshing_rows.set(false);
    }

    fn set_feedback(&self, text: String, is_error: bool) {
        let activation_error = self.activation_error.borrow();
        let error = activation_error
            .as_ref()
            .filter(|(query, _)| query == self.query.text().as_str())
            .map(|(_, error)| error);
        if is_error || error.is_some() {
            self.feedback.add_css_class("error");
        } else {
            self.feedback.remove_css_class("error");
        }
        self.feedback
            .set_label(error.map_or(text.as_str(), String::as_str));
    }

    fn report_error(&self, error: &str) {
        *self.activation_error.borrow_mut() =
            Some((self.query.text().to_string(), error.to_owned()));
        self.feedback.add_css_class("error");
        self.feedback.set_label(error);
    }

    fn dismiss(&self) {
        if !self.dismissing.replace(true) {
            close_dialog(&self.dialog);
        }
    }

    fn preview(&self, item: &Vim9SimpleQuery) {
        if self.closed.get()
            || self.dismissing.get()
            || *self.last_query.borrow() != self.query.text().as_str()
            || !self
                .targets
                .borrow()
                .iter()
                .any(|row| matches!(row, QuickOpenTarget::Simple(shown) if shown == item))
        {
            return;
        }
        let state = self.session.snapshot();
        self.dispatch(
            item.peek(&state)
                .ok_or("This preview is unavailable. Edit the search or choose a file item.")
                .and_then(|preview| preview.command(&state)),
        );
    }

    fn file_action(&self, item: &Vim9SimpleQuery, action: Vim9FileAction) {
        if self.closed.get()
            || self.dismissing.get()
            || *self.last_query.borrow() != self.query.text().as_str()
            || !self
                .targets
                .borrow()
                .iter()
                .any(|row| matches!(row, QuickOpenTarget::Simple(shown) if shown == item))
        {
            return;
        }
        let state = self.session.snapshot();
        self.dispatch(
            item.file_action(action, &state)
                .ok_or("This file action is no longer available. Reopen Quick Open.")
                .and_then(|item| item.command(&state)),
        );
    }

    fn activate(&self, target: &QuickOpenTarget) {
        if self.dismissing.get() || !self.targets.borrow().contains(target) {
            return;
        }
        // Query and stable row identity were reconciled by the caller. Check
        // live eligibility again immediately before sending the typed action.
        self.dispatch(target.command(&self.session.snapshot()));
    }

    fn dispatch(&self, command: Result<Vim9Command, &'static str>) {
        let command = match command {
            Ok(command) => command,
            Err(error) => {
                self.report_error(error);
                return;
            }
        };
        match self.session.send(command) {
            Ok(_) => {
                self.message.set_label("");
                self.dismiss();
            }
            Err(error) => self.report_error(&visible(&error.to_string())),
        }
    }
}

fn quick_open_prompt(editor: &Vim9Snapshot) -> &'static str {
    if Vim9SimpleQuery::parse("[", editor).is_some() {
        "File:line, >command, [test, [git, [error, @symbol…"
    } else if Vim9SimpleQuery::quickfix_results(editor) {
        "File:line, >command, @symbol, %buffer, =problem, &error…"
    } else if Vim9SimpleQuery::extended(editor) {
        "File:line, :line, >command, @symbol, !text, $commit, &quickfix…"
    } else if Vim9SimpleQuery::supported(editor) {
        "File:line, :line, >command, @symbol, #workspace, !text…"
    } else {
        "File[:line[:column]], :line[:column], or >command…"
    }
}

fn quick_open_help(editor: &Vim9Snapshot) -> Option<String> {
    if !Vim9SimpleQuery::supported(editor) {
        return None;
    }
    let examples = if Vim9SimpleQuery::quickfix_results(editor) {
        "%lib, =unused or &error"
    } else {
        "%lib or =unused"
    };
    let debug = if editor.workbench.debug_epoch != 0 {
        ">debug Breakpoints, Python, pytest, variables and stepping\n"
    } else {
        ""
    };
    let tests = if editor
        .capabilities
        .iter()
        .any(|id| id.starts_with("simple_test_"))
    {
        ">tests Run tests, see results or jump to failures\n"
    } else {
        ""
    };
    let extra = if Vim9SimpleQuery::extended(editor) {
        "] Compare ref · $ Commits · + Search changes\n\
         & Quickfix · ' Recent files · ? Key bindings\n"
    } else {
        ""
    };
    let file = if Vim9SimpleQuery::parse("[", editor).is_some() {
        "[ This file · try [test login, [git or [error\n\
         >inspector Show or hide the file sidebar\n"
    } else {
        ""
    };
    Some(format!(
        "@ Document symbols · # Workspace symbols · ! Search text\n\
         = Problems · ~ Windows · % Buffers · ^ TODOs\n\
         Try {examples} to jump to a native match\n\
         , Recent edits · ; Task output · * Related files\n\
         {extra}{file}{tests}{debug}Use ./ for a literal filename"
    ))
}

fn destination(query: &Vim9QuickOpenQuery) -> String {
    match query.location {
        Some((line, Some(column))) => format!("line {line}, byte column {column}"),
        Some((line, None)) => format!("line {line}"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn selected_test_actions_preserve_identity_and_reject_removed_results() {
        let mut state: Vim9Snapshot = serde_json::from_value(serde_json::json!({
            "connected": true, "mode":"n", "file":"/src/test.py", "root":"/src",
            "window":1001, "buffer":4, "line":1, "column":2, "changedtick":5, "line_count":24,
            "capabilities":["simple_quick_query","simple_quick_query_v3","simple_inspector",
                "simple_file_results","simple_file_items","simple_file_peek","simple_file_actions"],
            "file_items":[{"label":"test_login","detail":"test failed","kind":"test",
                "line":14,"column":5,"fingerprint":"a".repeat(64), "actions":["run","debug","failure","log"]}]
        })).unwrap();
        let rows = Vim9SimpleQuery::parse("[test", &state)
            .unwrap()
            .rows(&state, 9);
        assert!(rows[1].file_actions(&state).is_empty());
        for action in rows[0].file_actions(&state) {
            let bound = rows[0].file_action(action, &state).unwrap();
            let wire = serde_json::to_value(bound.command(&state).unwrap()).unwrap();
            assert_eq!(wire["action"], "workbench_file_action");
            let mut changed = state.clone();
            changed.file_items = Default::default();
            assert!(bound.command(&changed).is_err());
        }
        assert!(rows[0].file_actions(&state).contains(&Vim9FileAction::Run));
        state.capabilities.retain(|id| id != "simple_file_actions");
        assert!(rows[0].file_action(Vim9FileAction::Run, &state).is_none());
    }

    #[test]
    fn source_preview_is_bound_to_the_displayed_item_and_optional_protocol() {
        let mut state: Vim9Snapshot = serde_json::from_value(serde_json::json!({
            "connected": true, "mode":"n", "file":"/src/test.py", "root":"/src",
            "window":1001, "buffer":4, "line":1, "column":2, "changedtick":5, "line_count":24,
            "capabilities":["simple_quick_query","simple_quick_query_v3","simple_inspector",
                "simple_file_results","simple_file_items","simple_file_peek"],
            "file_items":[{"label":"test_login","detail":"test failed","kind":"test",
                "line":14,"column":5,"fingerprint":"a".repeat(64)}]
        }))
        .unwrap();
        let query = Vim9SimpleQuery::parse("[test", &state).unwrap();
        let rows = query.rows(&state, 9);
        assert_eq!(rows.len(), 2);
        assert!(rows[1].peek(&state).is_none());
        let preview = rows[0].peek(&state).unwrap();
        let wire = serde_json::to_value(preview.command(&state).unwrap()).unwrap();
        assert_eq!(wire["action"], "workbench_peek");
        assert_eq!(wire["file_item"]["fingerprint"], "a".repeat(64));
        state.capabilities.retain(|id| id != "simple_file_peek");
        assert!(preview.command(&state).is_err());
        assert!(rows[0].peek(&state).is_none());
        assert!(rows[0].command(&state).is_ok());
    }

    #[test]
    fn file_inspector_help_requires_a_negotiated_query() {
        let editor = Vim9Snapshot::default();
        assert!(!quick_open_help(&editor)
            .unwrap_or_default()
            .contains("[ This file"));
        assert!(!quick_open_prompt(&editor).contains("[test"));
    }

    use super::*;

    #[test]
    fn quick_open_hints_track_the_advertised_picker_set() {
        let mut editor = Vim9Snapshot::default();
        assert!(quick_open_help(&editor).is_none());
        editor.capabilities.push("simple_quick_query".into());
        let basic = quick_open_prompt(&editor);
        let help = quick_open_help(&editor).unwrap();
        assert!(help.contains("% Buffers"));
        assert!(!help.contains("$ Commits"));

        editor.capabilities.push("simple_quick_query_v2".into());
        assert_ne!(quick_open_prompt(&editor), basic);
        let help = quick_open_help(&editor).unwrap();
        for prefix in ["]", "$", "+", "&", "'", "?"] {
            assert!(help.contains(&format!("{prefix} ")));
            assert!(Vim9SimpleQuery::parse(prefix, &editor).is_some());
        }
    }

    fn simple_editor() -> Vim9Snapshot {
        Vim9Snapshot {
            connected: true,
            mode: "n".into(),
            root: "/src".into(),
            file: "/src/main.rs".into(),
            window: 1003,
            buffer: 7,
            changedtick: 18,
            line: 42,
            column: 9,
            ..Default::default()
        }
    }

    #[test]
    fn quickfix_rows_keep_the_original_list_and_vim_picker() {
        let mut editor = simple_editor();
        editor.capabilities = vec![
            "simple_quick_query".into(),
            "simple_quick_query_v2".into(),
            "simple_finder_quickfix".into(),
        ];
        editor.quickfix.count = 1;
        editor.quickfix.list_id = 27;
        editor.quickfix.changedtick = 4;
        editor
            .quickfix
            .items
            .push(jterm_core::vim9::Vim9QuickfixItem {
                index: 1,
                file: "/src/lib.rs".into(),
                line: 14,
                column: 7,
                kind: "E".into(),
                text: "error in lib".into(),
                fingerprint: "f".repeat(64),
            });
        let query = Vim9SimpleQuery::parse("&error", &editor).unwrap();
        let fallback = quick_open_prompt(&editor);
        assert!(!quick_open_help(&editor).unwrap().contains("&error"));
        assert_eq!(query.rows(&editor, 9), std::slice::from_ref(&query));

        editor.capabilities.push("simple_quickfix_results".into());
        assert_ne!(quick_open_prompt(&editor), fallback);
        assert!(quick_open_help(&editor).unwrap().contains("&error"));
        let rows = query.rows(&editor, 9);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].is_direct());
        assert_eq!(rows[1], query);
        let result = QuickOpenTarget::Simple(rows[0].clone());
        assert!(matches!(
            result.command(&editor),
            Ok(Vim9Command::WorkbenchPick { .. })
        ));

        editor.quickfix.changedtick += 1;
        assert!(result.command(&editor).is_err());
        assert!(!result.same_item(&QuickOpenTarget::Simple(query.rows(&editor, 9)[0].clone())));
        editor.quickfix.changedtick -= 1;
        editor.quickfix.list_id += 1;
        assert!(result.command(&editor).is_err());
        assert!(QuickOpenTarget::Simple(query.clone())
            .command(&editor)
            .is_ok());
        editor.workbench.remote.connected = true;
        assert_eq!(quick_open_prompt(&editor), fallback);
        assert_eq!(query.rows(&editor, 9), std::slice::from_ref(&query));
    }

    #[test]
    fn debug_menu_does_not_retarget_a_new_stop_on_the_same_source_line() {
        let mut source = simple_editor();
        source.capabilities.push("simple_quick_query".into());
        source.capabilities.push("simple_debug_next".into());
        source.workbench.debug_epoch = 17;
        assert!(quick_open_help(&source).unwrap().contains(">debug"));
        let action = Vim9PaletteCommand::Workbench(Vim9WorkbenchAction::SimpleDebugNext);
        let target = QuickOpenTarget::Command(action, QuickSource::at(&source));
        assert!(matches!(
            target.command(&source),
            Ok(Vim9Command::WorkbenchDebug {
                debug_epoch: 17,
                ..
            })
        ));
        source.workbench.debug_epoch += 1;
        assert!(target.command(&source).is_err());
    }

    #[test]
    fn tests_filter_uses_live_capabilities_and_the_displayed_source() {
        let mut editor = simple_editor();
        let query = vim9_palette_query(">tests").unwrap();
        let commands = vim9_palette_matches(query, usize::MAX);
        let has_setup = Vim9WorkbenchAction::ALL
            .iter()
            .any(|action| action.capability() == "simple_test_setup");
        assert_eq!(commands.len(), if has_setup { 8 } else { 7 });
        for command in commands {
            let Vim9PaletteCommand::Workbench(action) = command else {
                panic!("unexpected command in the tests group")
            };
            assert!(action.capability().starts_with("simple_test_"));
            let target = QuickOpenTarget::Command(command, QuickSource::at(&editor));
            editor.capabilities = vec!["simple_quick_query".into(), action.capability().into()];
            assert!(quick_open_help(&editor).unwrap().contains(">tests"));
            assert!(
                matches!(target.command(&editor), Ok(Vim9Command::Workbench {
                command: actual, line: 42, ..
            }) if actual == action)
            );
            editor.line += 1;
            assert!(target.command(&editor).is_err());
            editor.line -= 1;
            editor.capabilities.pop();
            assert!(!quick_open_help(&editor).unwrap().contains(">tests"));
            assert!(target.command(&editor).is_err());
        }
    }

    #[test]
    fn quick_actions_follow_query_capabilities_and_displayed_source() {
        let mut editor = simple_editor();
        assert!(QuickAction::available("", &editor).is_empty());
        editor.capabilities = vec!["simple_changes".into(), "simple_quick_open".into()];
        for query in ["src", ">", " "] {
            assert!(QuickAction::available(query, &editor).is_empty());
        }
        let items = QuickAction::available("", &editor);
        assert_eq!(
            items.iter().map(|(_, label)| *label).collect::<Vec<_>>(),
            ["Quick Open", "Changes"]
        );
        let open = items[0].0;
        assert!(matches!(
            open.command(&editor),
            Ok(Vim9Command::Workbench {
                command: Vim9WorkbenchAction::SimpleQuickOpen,
                window: 1003,
                buffer: 7,
                changedtick: 18,
                line: 42,
                column: 9,
            })
        ));
        let rejects = |change: fn(&mut Vim9Snapshot)| {
            let mut changed = editor.clone();
            change(&mut changed);
            assert!(open.command(&changed).is_err());
        };
        rejects(|s| s.window += 1);
        rejects(|s| s.buffer += 1);
        rejects(|s| s.changedtick += 1);
        rejects(|s| s.line += 1);
        rejects(|s| s.column += 1);
        rejects(|s| s.waiting_for_input = true);
        rejects(|s| s.connected = false);
        rejects(|s| s.capabilities.clear());
        editor.waiting_for_input = true;
        assert!(QuickAction::available("", &editor).is_empty());
    }

    #[test]
    fn stable_rows_preserve_selection_but_do_not_replay_an_old_destination() {
        let file = Vim9ProjectFile {
            path: PathBuf::from("/project/sample.txt"),
            relative: "sample.txt".into(),
        };
        let query = Vim9QuickOpenQuery {
            file_query: "sample".into(),
            location: Some((2, None)),
            current_buffer: false,
        };
        let before = QuickOpenTarget::File {
            file: Some(file.clone()),
            query: query.clone(),
        };
        let after = QuickOpenTarget::File {
            file: Some(file),
            query: Vim9QuickOpenQuery {
                location: Some((3, None)),
                ..query
            },
        };
        assert!(before.same_item(&after));
        assert_ne!(
            before, after,
            "a delayed row must retain its original location identity"
        );
        let source = QuickSource::at(&Vim9Snapshot::default());
        let command = QuickOpenTarget::Command(Vim9PaletteCommand::Save, source);
        assert!(!before.same_item(&command));
        assert!(command.same_item(&QuickOpenTarget::Command(Vim9PaletteCommand::Save, source)));
        assert!(!command.same_item(&QuickOpenTarget::Command(
            Vim9PaletteCommand::SaveAll,
            source
        )));
    }

    #[test]
    fn positions_accept_only_positive_numeric_coordinates() {
        assert_eq!(parse_position(" 42 "), Ok((42, None)));
        assert_eq!(parse_position("7: 3"), Ok((7, Some(3))));
        for input in [
            "",
            "0",
            "-1",
            "1:0",
            "1:",
            "1:2:3",
            "2147483648",
            "1:2147483648",
            "2|quit!",
            "1\nqa!",
            "18446744073709551616",
        ] {
            assert!(
                parse_position(input).is_err(),
                "accepted invalid position {input:?}"
            );
        }
    }
}

#[cfg(test)]
mod paging_tests {
    use super::*;

    #[test]
    fn page_selection_clamps_at_both_ends_without_wrapping() {
        assert_eq!(paged_list_index(None, 40, 8), 0);
        assert_eq!(paged_list_index(Some(4), 40, 8), 12);
        assert_eq!(paged_list_index(Some(4), 40, -8), 0);
        assert_eq!(paged_list_index(Some(38), 40, 8), 39);
        assert_eq!(paged_list_index(Some(0), 0, 8), 0);
    }

    #[test]
    #[ignore = "requires a GTK display; run under Xvfb with one test thread"]
    fn native_page_keys_preserve_query_focus_and_modifier_shortcuts() {
        gtk::init().unwrap();
        let entry = gtk::SearchEntry::new();
        let list = gtk::ListBox::new();
        for index in 0..40 {
            list.append(&gtk::Label::new(Some(&format!("Result {index}"))));
        }
        let scroll = gtk::ScrolledWindow::builder()
            .child(&list)
            .height_request(180)
            .build();
        let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
        layout.append(&entry);
        layout.append(&scroll);
        let window = gtk::Window::builder()
            .child(&layout)
            .default_width(400)
            .default_height(240)
            .build();
        list_navigation(&entry, &list);
        window.present();
        entry.grab_focus();
        let context = glib::MainContext::default();
        for _ in 0..40 {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        list.select_row(list.row_at_index(0).as_ref());
        let controller = entry
            .observe_controllers()
            .iter::<glib::Object>()
            .filter_map(Result::ok)
            .filter_map(|controller| controller.downcast::<gtk::EventControllerKey>().ok())
            .find(|controller| controller.name().as_deref() == Some("vim9-native-list-navigation"))
            .unwrap();
        let page = (scroll.vadjustment().page_size()
            / f64::from(list.row_at_index(0).unwrap().height()))
        .floor() as i32;
        assert!(controller.emit_by_name::<bool>(
            "key-pressed",
            &[&gdk::Key::Page_Down, &0u32, &gdk::ModifierType::empty()]
        ));
        assert_eq!(list.selected_row().unwrap().index(), page.clamp(1, 39));
        let selected = list.selected_row().unwrap().index();
        for modifiers in [
            gdk::ModifierType::CONTROL_MASK,
            gdk::ModifierType::SHIFT_MASK,
            gdk::ModifierType::ALT_MASK,
            gdk::ModifierType::SUPER_MASK,
        ] {
            assert!(!controller
                .emit_by_name::<bool>("key-pressed", &[&gdk::Key::Page_Down, &0u32, &modifiers]));
        }
        assert_eq!(list.selected_row().unwrap().index(), selected);
        assert!(
            entry.has_focus()
                || gtk::prelude::GtkWindowExt::focus(&window)
                    .unwrap()
                    .is_ancestor(&entry)
        );
        assert!(controller.emit_by_name::<bool>(
            "key-pressed",
            &[&gdk::Key::Page_Up, &0u32, &gdk::ModifierType::empty()]
        ));
        assert_eq!(list.selected_row().unwrap().index(), 0);

        // Keep a reference alive across repeated refreshes as a pending
        // row-activated callback would. Index zero must now own a new row.
        let other = gtk::ListBox::new();
        for _ in 0..3 {
            let retained = list.selected_row().unwrap();
            assert_eq!(live_row_index(&list, &retained), Some(0));
            clear_results(&list);
            assert!(list.selected_row().is_none());
            assert!(retained.parent().is_none());
            assert_eq!(live_row_index(&list, &retained), None);
            list.append(&gtk::Label::new(Some("New result")));
            list.select_row(list.row_at_index(0).as_ref());
            let replacement = list.selected_row().unwrap();
            assert_ne!(replacement, retained);
            assert_eq!(live_row_index(&list, &replacement), Some(0));
            assert_eq!(live_row_index(&list, &retained), None);
            other.append(&retained);
            assert_eq!(live_row_index(&other, &retained), Some(0));
            assert_eq!(live_row_index(&list, &retained), None);
            other.remove(&retained);
        }
        window.close();
    }
}
