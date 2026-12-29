//! Tab-strip placement, sidebar view, and navigation presentation operations.
//!
//! This remains part of the same Relm4 `AppModel`; it only moves GTK presentation
//! helpers out of the component lifecycle implementation.

use super::*;
use std::cell::Cell;

#[derive(Clone)]
pub(crate) struct TabRowReveal {
    strips: [glib::WeakRef<gtk::Box>; 2],
    navigation: glib::WeakRef<gtk::ScrolledWindow>,
    active: Rc<Cell<Option<u64>>>,
    pending: Rc<Cell<bool>>,
}

impl TabRowReveal {
    pub(crate) fn new(
        strips: [&gtk::Box; 2],
        tab_scrollers: [&gtk::ScrolledWindow; 2],
        navigation: &gtk::ScrolledWindow,
    ) -> Self {
        let reveal = Self {
            strips: strips.map(|strip| strip.downgrade()),
            navigation: navigation.downgrade(),
            active: Rc::new(Cell::new(None)),
            pending: Rc::new(Cell::new(false)),
        };
        for strip in strips {
            let reveal = reveal.clone();
            strip.connect_map(move |_| reveal.schedule());
        }
        for scroller in tab_scrollers.into_iter().chain([navigation]) {
            let adjustment = scroller.vadjustment();
            let page = Cell::new(adjustment.page_size());
            let reveal = reveal.clone();
            adjustment.connect_changed(move |adjustment| {
                // A new viewport height can clip the active row. Scrolling
                // itself must leave the user's reading position alone.
                if page.replace(adjustment.page_size()) != adjustment.page_size() {
                    reveal.schedule();
                }
            });
        }
        reveal
    }

    fn update(&self, active: Option<u64>, rebuilt: bool) {
        if self.active.replace(active) != active || rebuilt {
            self.schedule();
        }
    }

    fn schedule(&self) {
        let Some(window) = self
            .navigation
            .upgrade()
            .and_then(|navigation| navigation.root().and_downcast::<gtk::Window>())
        else {
            return;
        };
        if self.pending.replace(true) {
            return;
        }
        let reveal = self.clone();
        let after_layout = Cell::new(false);
        window.add_tick_callback(move |window, _| {
            if !after_layout.replace(true) {
                return glib::ControlFlow::Continue;
            }
            reveal.pending.set(false);
            // A focused search or file editor takes priority over a tab row
            // when expanding or resizing the shared navigation viewport.
            if let Some(editor) = reveal.focused_navigation_editor(window) {
                reveal_widget(&editor, true);
                return glib::ControlFlow::Break;
            }
            if let Some(active) = reveal.active.get() {
                let name = format!("tab-{active}");
                for strip in reveal.strips.iter().filter_map(glib::WeakRef::upgrade) {
                    if !strip.is_mapped() {
                        continue;
                    }
                    let mut row = strip.first_child();
                    while let Some(widget) = row {
                        if let Some(button) = widget
                            .first_child()
                            .filter(|child| child.is_mapped() && child.widget_name() == name)
                        {
                            reveal_widget(&button, false);
                            break;
                        }
                        row = widget.next_sibling();
                    }
                }
            }
            glib::ControlFlow::Break
        });
    }

    fn focused_navigation_editor(&self, window: &gtk::Window) -> Option<gtk::Widget> {
        let navigation = self.navigation.upgrade()?;
        let focus = gtk::prelude::RootExt::focus(window)?;
        if !focus.is_mapped()
            || !focus.is::<gtk::Editable>()
            || !crate::widget_is_within(focus.clone(), navigation.upcast_ref())
        {
            return None;
        }
        // The text delegate can sit inside an internal container. Reveal
        // the whole entry, including the padding around its delegate.
        std::iter::successors(Some(focus.clone()), gtk::prelude::WidgetExt::parent)
            .take_while(|widget| widget != navigation.upcast_ref::<gtk::Widget>())
            .find(|widget| widget.is::<gtk::Entry>() || widget.is::<gtk::SearchEntry>())
            .or(Some(focus))
    }
}

pub(crate) fn reveal_widget(row: &gtk::Widget, editor: bool) {
    // A list viewport can be inside the scrolling navigation column. Measure
    // before either adjustment moves, since GTK applies both next frame.
    let mut viewports = Vec::new();
    let mut parent = row.parent();
    while let Some(widget) = parent {
        parent = widget.parent();
        let Some(viewport) = widget.downcast_ref::<gtk::Viewport>() else {
            continue;
        };
        if let (Some(bounds), Some(adjustment)) =
            (row.compute_bounds(viewport), viewport.vadjustment())
        {
            if bounds.height() > 0.0 && adjustment.page_size() > 0.0 {
                viewports.push((
                    adjustment,
                    f64::from(bounds.y()),
                    f64::from(bounds.height()),
                ));
            }
        }
    }
    let mut inner_scroll = 0.0;
    for (adjustment, top, height) in viewports {
        let page = adjustment.page_size();
        let old = adjustment.value();
        let lower = adjustment.lower();
        let upper = (adjustment.upper() - page).max(lower);
        let inset = if editor {
            // Keep the entry border and focus ring clear of the clipping
            // edge when the viewport has room around the focused field.
            height.min(((page - height) / 2.0).max(0.0))
        } else {
            0.0
        };
        let shift = row_reveal_delta(top - inner_scroll - inset, height + 2.0 * inset, page);
        let new = (old + shift).clamp(lower, upper);
        if (new - old).abs() >= 0.5 {
            adjustment.set_value(new);
            inner_scroll += adjustment.value() - old;
        }
    }
}

fn row_reveal_delta(top: f64, height: f64, page: f64) -> f64 {
    let bottom = top + height;
    if height <= page {
        0.0_f64.clamp(bottom - page, top)
    } else if bottom <= 0.0 || top >= page {
        top
    } else {
        0.0
    }
}

impl AppModel {
    pub(crate) fn toggle_sidebar(&mut self) {
        if self.shell.navigation_can_dock() {
            self.set_sidebar_visible(!self.sidebar_visible, true);
        } else {
            self.shell.toggle_navigation_drawer();
        }
    }

    pub(crate) fn open_agent_sessions(&mut self) {
        self.apply_sidebar_view(config::SidebarView::Tabs, false);
        if self.shell.navigation_can_dock() {
            self.set_sidebar_visible(true, false);
        } else {
            self.shell.show_navigation_drawer();
        }
        if self.agent_workspace_expander.is_mapped() {
            self.agent_workspace_expander.set_expanded(true);
            self.session_sidebar.focus_search();
            self.tab_row_reveal.schedule();
        }
    }

    pub(crate) fn open_tab_filter(&mut self) {
        let docked = self.shell.navigation_can_dock();
        if docked {
            self.set_sidebar_visible(true, false);
            self.config.borrow_mut().sidebar_visible = true;
        }
        self.apply_sidebar_view(config::SidebarView::Tabs, true);
        if !docked {
            self.shell.show_navigation_drawer();
        }
        if self.terminals_expander.is_mapped() {
            self.terminals_expander.set_expanded(true);
            self.tab_filter_control.emit(sidebar::TabFilterMsg::Focus);
            self.tab_row_reveal.schedule();
        }
    }

    fn tab_filter_focused(&self) -> bool {
        let entry = self.tab_filter_control.widget();
        entry.is_mapped()
            && gtk::prelude::RootExt::focus(&self.window)
                .is_some_and(|focus| widget_is_within(focus, entry.upcast_ref()))
    }

    pub(crate) fn dismiss_tab_filter_drawer(&self) {
        // GtkSearchEntry consumes Escape before the drawer's bubble handler.
        if !self.shell.navigation_can_dock() && self.tab_filter_focused() {
            self.shell.toggle_navigation_drawer();
        }
    }

    pub(crate) fn set_tab_filter(&mut self, text: String) {
        if text != self.tab_filter {
            self.tab_filter = text;
            let filter = crate::tab_navigation::TabFilter::parse(&self.tab_filter);
            let entry = self.tab_filter_control.widget();
            if filter.error().is_some() {
                entry.add_css_class("error");
            } else {
                entry.remove_css_class("error");
            }
            entry.set_tooltip_text(Some(
                filter.error().unwrap_or(crate::tab_navigation::FILTER_HELP),
            ));
            entry.update_property(&[gtk::accessible::Property::Description(
                filter.error().unwrap_or(crate::tab_navigation::FILTER_HELP),
            )]);
            self.sync_tab_strip();
        }
    }

    pub(crate) fn activate_tab_filter(&mut self, text: String, sender: &ComponentSender<AppModel>) {
        if !self.tab_filter_focused() || self.tab_filter_control.widget().text().as_str() != text {
            return;
        }
        // Project the current text through the strip's normal visibility
        // rules, including private titles and dedicated agent attachments.
        self.set_tab_filter(text);
        if let Some(id) = self.tab_navigation.sole_match(&self.tab_filter) {
            self.select_tab(id, sender);
        }
    }

    /// Apply sidebar visibility and optionally persist the user's choice.
    pub(crate) fn set_sidebar_visible(&mut self, visible: bool, persist: bool) {
        if persist {
            self.file_tree_user_operation_revision
                .set(self.file_tree_user_operation_revision.get().wrapping_add(1));
        }
        self.sidebar_visible = visible;
        self.sidebar_box.set_visible(visible);
        self.shell.set_navigation_visible(visible);
        if visible && self.sidebar_view.get() == config::SidebarView::Files {
            self.file_tree_revalidate_due();
        }
        if persist {
            self.config.borrow_mut().sidebar_visible = visible;
            self.persist_config();
        }
    }

    pub(crate) fn toggle_file_tree(&mut self) {
        let files_open =
            self.file_tree_view.is_mapped() && self.file_tree_view.is_ancestor(&self.sidebar_box);
        let docked = self.shell.navigation_can_dock();
        if !files_open {
            if docked && !self.sidebar_visible {
                self.set_sidebar_visible(true, false);
                // Save visibility and the selected page together.
                self.config.borrow_mut().sidebar_visible = true;
            }
            self.apply_sidebar_view(config::SidebarView::Files, true);
        } else if docked {
            self.set_sidebar_visible(false, true);
        }

        if !docked && self.sidebar_box.is_mapped() == files_open {
            self.shell.toggle_navigation_drawer();
            if !files_open {
                self.file_tree_revalidate_due();
            }
        }
    }

    pub(crate) fn persist_sidebar_widths_debounced(&self, sender: &ComponentSender<AppModel>) {
        let generation = self.sidebar_width_persist_generation.get().wrapping_add(1);
        self.sidebar_width_persist_generation.set(generation);
        let sender = sender.clone();
        let token = self.sidebar_width_persist_generation.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
            if token.get() == generation {
                sender.input(AppMsg::PersistSidebarWidths(generation));
            }
        });
    }

    /// Move the tab strip into the holder matching the current placement and
    /// flip its orientation; sidebar = vertical list, top bar = horizontal.
    pub(crate) fn apply_tab_placement(&self) {
        use config::TabPlacement;
        let placement = config::TabPlacement::Sidebar;
        self.tab_placement.set(placement);

        self.tab_strip_scroll.set_child(None::<&gtk::Widget>);
        self.top_tab_scroll.set_child(None::<&gtk::Widget>);

        match placement {
            TabPlacement::Sidebar => {
                self.tab_strip.set_orientation(gtk::Orientation::Vertical);
                self.tab_strip.set_valign(gtk::Align::Start);
                self.tab_strip.set_hexpand(false);
                self.tab_strip.set_vexpand(true);
                self.tab_strip.set_width_request(-1);
                self.tab_strip.remove_css_class("top-tabs");
                self.tab_strip_scroll.set_child(Some(&self.tab_strip));
            }
            TabPlacement::TopBar => {
                self.tab_strip.set_orientation(gtk::Orientation::Horizontal);
                self.tab_strip.set_valign(gtk::Align::Center);
                self.tab_strip.set_hexpand(true);
                self.tab_strip.set_vexpand(false);
                // Do not let the sum of every tab's minimum width become the
                // application's minimum width. The viewport owns overflow.
                self.tab_strip.set_width_request(1);
                self.tab_strip.add_css_class("top-tabs");
                self.top_tab_scroll.set_child(Some(&self.tab_strip));
            }
        }

        // Resize each existing strip row for the new orientation.
        let mut child = self.tab_strip.first_child();
        while let Some(c) = child {
            self.apply_strip_row_placement(&c);
            child = c.next_sibling();
        }

        // The Tabs sidebar view stays available in both placements: with the
        // strip in the top bar the sidebar shows the mirror list instead, so
        // tabs remain visible in two places at once rather than moving.
        self.sidebar_toggle
            .emit(sidebar_toggle::SidebarToggleMsg::SetTabsEnabled(true));
        self.apply_sidebar_view(self.sidebar_view.get(), false);

        self.sync_tab_bar_visibility();
    }

    /// Show one sidebar view (tab list vs file tree) and reflect it in the
    /// segmented buttons. When `persist`, remember the choice in config.
    pub(crate) fn apply_sidebar_view(&self, view: config::SidebarView, persist: bool) {
        if persist {
            // A pending auto-follow/retry must not undo an explicit sidebar
            // choice. This revision changes without clearing the observed SSH
            // key, so the same argv stays deduplicated after cancellation.
            self.file_tree_user_operation_revision
                .set(self.file_tree_user_operation_revision.get().wrapping_add(1));
        }
        use config::SidebarView;
        match view {
            SidebarView::Tabs => self.sidebar_stack.set_visible_child_name(
                if jterm_core::reference_conversation::fixture_enabled() {
                    "reference-recent"
                } else {
                    "sessions"
                },
            ),
            SidebarView::Files => {
                if persist {
                    self.shell.show_files_navigation();
                }
                self.sidebar_stack.set_visible_child_name("files");
                self.file_tree_revalidate_due();
            }
        }
        self.sidebar_toggle
            .emit(sidebar_toggle::SidebarToggleMsg::SetView(view));

        if persist {
            self.sidebar_view.set(view);
            self.config.borrow_mut().sidebar_view = view;
            self.persist_config();
        }
        if view == SidebarView::Files && self.sidebar_visible {
            self.file_tree_revalidate_due();
        }
    }

    /// Size tab rows for the active placement. Top-bar tabs use the persisted
    /// draggable width; sidebar rows fill the available column.
    pub(crate) fn apply_strip_row_placement(&self, row: &gtk::Widget) {
        match self.tab_placement.get() {
            config::TabPlacement::Sidebar => {
                row.set_hexpand(true);
                let mut child = row.first_child();
                while let Some(widget) = child {
                    if let Ok(button) = widget.clone().downcast::<gtk::ToggleButton>() {
                        if button.has_css_class("tab-strip-btn") {
                            button.set_hexpand(true);
                            button.set_width_request(-1);
                        }
                    }
                    child = widget.next_sibling();
                }
            }
            config::TabPlacement::TopBar => {
                row.set_hexpand(false);
                let width = self.config.borrow().tab_width as i32;
                let mut child = row.first_child();
                while let Some(widget) = child {
                    if let Ok(button) = widget.clone().downcast::<gtk::ToggleButton>() {
                        if button.has_css_class("tab-strip-btn") {
                            button.set_hexpand(false);
                            button.set_width_request(width);
                        }
                    }
                    child = widget.next_sibling();
                }
            }
        }
    }

    /// Keep the top-bar tab strip visible even for a lone tab so its title and
    /// tab actions remain available in the configured placement.
    ///
    /// The sidebar's "tabs" page holds two lists: the real strip's holder and
    /// the mirror. Exactly one is shown, decided by where the strip currently
    /// lives, so the page never renders an empty holder or a duplicate list.
    pub(crate) fn sync_tab_bar_visibility(&self) {
        match self.tab_placement.get() {
            config::TabPlacement::Sidebar => {
                self.tab_strip_scroll.set_visible(true);
                self.sidebar_tab_scroll.set_visible(false);
                self.top_tab_scroll.set_visible(false);
            }
            config::TabPlacement::TopBar => {
                self.tab_strip_scroll.set_visible(false);
                self.sidebar_tab_scroll.set_visible(true);
                self.top_tab_scroll.set_visible(false);
            }
        }
    }

    /// Update a tab's displayed title without replacing its button.
    ///
    /// Some terminal applications (notably Codex CLI) animate an OSC title by
    /// cycling a leading spinner glyph. Rebuilding the whole strip for every
    /// frame destroys the button between pointer press and release, so GTK
    /// never emits `clicked`. Keeping the existing widget alive also avoids a
    /// surprising amount of layout and session-persistence work.
    pub(crate) fn update_tab_title_widget(&self, id: u64) -> bool {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return false;
        };
        let title = tab.display_title().to_string();
        let real_title = tab.title.clone();
        let Some(index) = self.tab_rows.iter().position(|row| row.id == id) else {
            return false;
        };
        self.tab_rows.send(
            index,
            tab_strip::TabRowMsg::SetTitles {
                title: title.clone(),
                real_title: real_title.clone(),
            },
        );
        // The mirror filters identically, so the index matches; look it up
        // anyway rather than assume the two lists never drift.
        if let Some(index) = self.sidebar_tab_rows.iter().position(|row| row.id == id) {
            self.sidebar_tab_rows
                .send(index, tab_strip::TabRowMsg::SetTitles { title, real_title });
        }
        true
    }

    /// Flip the tab strip between the sidebar and the top bar, then persist.
    pub(crate) fn toggle_tab_placement(&mut self) {
        use config::TabPlacement;
        let next = match self.tab_placement.get() {
            TabPlacement::Sidebar => TabPlacement::TopBar,
            TabPlacement::TopBar => TabPlacement::Sidebar,
        };
        self.tab_placement.set(next);
        self.config.borrow_mut().tab_placement = next;
        self.apply_tab_placement();
        self.sync_tab_strip();
        self.persist_config();
    }

    pub(crate) fn rebuild_tab_strip(&mut self, _sender: &ComponentSender<AppModel>) {
        self.refresh_tab_strip(true);
    }

    /// Refresh row state without writing a session snapshot. Bell/activity and
    /// connection-state changes are presentation-only and can arrive often.
    pub(crate) fn sync_tab_strip(&mut self) {
        self.refresh_tab_strip(false);
    }

    pub(crate) fn refresh_tab_filter_after_panes_changed(&mut self) {
        if crate::tab_navigation::TabFilter::parse(&self.tab_filter).needs_panes() {
            self.sync_tab_strip();
        }
    }

    fn refresh_tab_strip(&mut self, persist: bool) {
        let config = self.config.borrow();
        let remote_hosts = dialogs::remote_picker::captured_menu_profiles(&config.remote_hosts);
        let tab_width = config.tab_width;
        drop(config);

        let matches = crate::tab_navigation::TabFilter::parse(&self.tab_filter);
        let sidebar = self.tab_placement.get() == config::TabPlacement::Sidebar;
        let rows: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(index, tab)| {
                !tab.panes
                    .iter()
                    .all(|pane| self.agent_session_tabs.values().any(|id| *id == pane.id))
                    && matches.matches(tab.display_title(), tab.filter_state(*index == self.active))
            })
            .map(|(index, tab)| tab_strip::TabRowInit {
                id: tab.id,
                target_index: index,
                title: tab.display_title().to_string(),
                real_title: tab.title.clone(),
                custom_title: tab.custom_title,
                active: index == self.active,
                bell: tab.bell,
                activity: tab.activity,
                marked: tab.marked,
                pinned: tab.pinned,
                private_title: tab.private_title,
                connection: tab.remote.as_ref().map(|remote| match remote.status {
                    ConnStatus::Connecting => tab_strip::ConnectionState::Connecting,
                    ConnStatus::Connected => tab_strip::ConnectionState::Connected,
                    ConnStatus::Disconnected => tab_strip::ConnectionState::Disconnected,
                }),
                remote_hosts: remote_hosts.clone(),
                tab_width,
                sidebar,
                drag_coordinator: self.tab_drag_coordinator.clone(),
            })
            .collect();

        // Both keyboard navigation and the sidebar mirror use this exact
        // projection, including filters and dedicated agent attachments.
        self.tab_navigation.refresh(
            self.tabs.get(self.active).map(|tab| tab.id),
            rows.iter().map(|row| (row.target_index, row.id)),
        );

        if matches.needs_active() {
            let navigation = self
                .tabs
                .iter()
                .enumerate()
                .filter(|(index, tab)| {
                    !tab.panes
                        .iter()
                        .all(|pane| self.agent_session_tabs.values().any(|id| *id == pane.id))
                        && matches.navigation_matches(
                            tab.display_title(),
                            tab.filter_state(*index == self.active),
                        )
                })
                .map(|(index, tab)| (index, tab.id));
            self.tab_navigation.set_navigation(navigation);
        }

        // The mirror is always a vertical list, whatever the strip's placement.
        let mirror_rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|row| tab_strip::TabRowInit {
                sidebar: true,
                ..row
            })
            .collect();
        let active = rows.iter().find(|row| row.active).map(|row| row.id);
        let rows_rebuilt = apply_tab_rows(&mut self.tab_rows, rows);
        let mirror_rebuilt = apply_tab_rows(&mut self.sidebar_tab_rows, mirror_rows);
        // A removed/replaced row may disappear without GTK delivering `leave`.
        // In-place presentation sync keeps the same live button, however, and
        // must not silently cancel its deliberate 450 ms hover preview.
        if rows_rebuilt || mirror_rebuilt {
            self.tab_drag_coordinator.invalidate_hover();
        }

        self.sync_tab_bar_visibility();
        self.tab_row_reveal
            .update(active, rows_rebuilt || mirror_rebuilt);
        if persist {
            self.persist_session();
        }
    }
}

/// Reconcile one tab list against the desired rows. Rows are patched in place
/// while the ids line up, because rebuilding a row destroys its button between
/// pointer press and release (see `update_tab_title_widget`).
fn apply_tab_rows(
    factory: &mut FactoryVecDeque<tab_strip::TabRow>,
    rows: Vec<tab_strip::TabRowInit>,
) -> bool {
    let same_rows = same_row_ids(
        factory.iter().map(|row| row.id),
        rows.iter().map(|row| row.id),
    );

    if same_rows {
        let updates: Vec<_> = factory
            .iter()
            .zip(rows.iter())
            .enumerate()
            .filter(|(_, (current, next))| !current.matches_init(next))
            .map(|(index, (_, next))| (index, next.clone()))
            .collect();
        for (index, row) in updates {
            factory.send(index, tab_strip::TabRowMsg::Sync(row));
        }
        false
    } else {
        let mut guard = factory.guard();
        guard.clear();
        for row in rows {
            guard.push_back(row);
        }
        true
    }
}

fn same_row_ids(
    current: impl ExactSizeIterator<Item = u64>,
    desired: impl ExactSizeIterator<Item = u64>,
) -> bool {
    current.len() == desired.len() && current.eq(desired)
}

#[cfg(test)]
mod tests {
    use super::{row_reveal_delta, same_row_ids};

    #[test]
    fn tab_reveal_moves_only_for_clipped_rows() {
        assert_eq!(row_reveal_delta(20.0, 32.0, 120.0), 0.0);
        assert_eq!(row_reveal_delta(-8.0, 32.0, 120.0), -8.0);
        assert_eq!(row_reveal_delta(105.0, 32.0, 120.0), 17.0);
        assert_eq!(row_reveal_delta(-8.0, 140.0, 120.0), 0.0);
        assert_eq!(row_reveal_delta(150.0, 140.0, 120.0), 150.0);
    }

    #[test]
    fn presentation_sync_keeps_hover_but_identity_changes_require_rebuild() {
        assert!(same_row_ids([10, 20].into_iter(), [10, 20].into_iter()));
        assert!(!same_row_ids([10, 20].into_iter(), [20, 10].into_iter()));
        assert!(!same_row_ids([10, 20].into_iter(), [10].into_iter()));
    }
}
