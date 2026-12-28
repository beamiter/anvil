//! Window-local tab navigation. History contains stable IDs only. The tab
//! strip supplies the exact visible order, including gaps left by filtering.

pub(crate) const FILTER_HELP: &str = "Filter visible titles or use is:pinned, is:marked, is:split, is:private, is:active and panes:2+. Prefix a condition with - to exclude it. title: searches literal title text.";

#[derive(Clone, Copy, Debug)]
pub(crate) struct TabState {
    pub pinned: bool,
    pub marked: bool,
    pub private: bool,
    pub active: bool,
    pub panes: usize,
}

pub(crate) struct TabFilter {
    scope: Option<crate::tab_scope::TabScope<'static>>,
    title: String,
    error: Option<&'static str>,
}

impl TabFilter {
    pub(crate) fn parse(query: &str) -> Self {
        match crate::tab_scope::TabScope::parse(query) {
            Ok(scope) => {
                let title = scope.title.to_lowercase();
                Self {
                    scope: Some(scope.state_only()),
                    title,
                    error: None,
                }
            }
            Err(error) => Self {
                scope: None,
                title: String::new(),
                error: Some(error),
            },
        }
    }
    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }
    pub(crate) fn needs_panes(&self) -> bool {
        self.scope.as_ref().is_some_and(|scope| scope.needs_panes())
    }
    pub(crate) fn needs_active(&self) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|scope| scope.needs_active())
    }
    pub(crate) fn matches(&self, title: &str, state: TabState) -> bool {
        let title = if state.private { "Private" } else { title };
        self.scope.as_ref().is_some_and(|scope| {
            scope.matches(
                state.pinned,
                state.marked,
                state.private,
                state.active,
                state.panes,
            )
        }) && (self.title.is_empty() || title.to_lowercase().contains(&self.title))
    }
    /// Cycling is allowed to move away from an active-only result. All other
    /// metadata and title conditions still constrain ordinary navigation.
    pub(crate) fn navigation_matches(&self, title: &str, mut state: TabState) -> bool {
        if !self.needs_active() {
            return self.matches(title, state);
        }
        state.active = true;
        if self.matches(title, state) {
            return true;
        }
        state.active = false;
        self.matches(title, state)
    }
}

#[cfg(test)]
pub(crate) fn title_filter(query: &str) -> impl Fn(&str) -> bool {
    let filter = TabFilter::parse(query);
    move |title| {
        filter.matches(
            title,
            TabState {
                pinned: false,
                marked: false,
                private: false,
                active: false,
                panes: 1,
            },
        )
    }
}

#[derive(Default)]
pub(crate) struct TabNavigation {
    visits: Vec<u64>,
    visible: Vec<(usize, u64)>,
    navigation: Option<Vec<(usize, u64)>>,
    active: Option<u64>,
}

impl TabNavigation {
    pub(crate) fn visit(&mut self, id: u64) {
        if self.visits.last() != Some(&id) {
            self.forget(id);
            self.visits.push(id);
        }
    }

    pub(crate) fn forget(&mut self, id: u64) {
        self.visits.retain(|&old| old != id);
    }

    pub(crate) fn refresh(
        &mut self,
        active: Option<u64>,
        rows: impl Iterator<Item = (usize, u64)>,
    ) {
        self.active = active;
        self.navigation = None;
        self.visible.clear();
        self.visible.extend(rows);
    }

    pub(crate) fn set_navigation(&mut self, rows: impl Iterator<Item = (usize, u64)>) {
        self.navigation = Some(rows.collect());
    }
    fn navigation_rows(&self) -> &[(usize, u64)] {
        self.navigation.as_deref().unwrap_or(&self.visible)
    }

    pub(crate) fn last_used(&self) -> Option<u64> {
        // Hovering over a drop target only previews it. Keep the original
        // pair intact until the user commits or cancels the drag.
        if self.visits.last().copied() != self.active || self.visits.len() < 2 {
            return None;
        }
        let visible: std::collections::HashSet<_> =
            self.navigation_rows().iter().map(|&(_, id)| id).collect();
        self.visits
            .iter()
            .rev()
            .skip(1)
            .copied()
            .find(|id| visible.contains(id))
    }

    pub(crate) fn sole_match(&self, filter: &str) -> Option<u64> {
        match self.visible.as_slice() {
            [(_, id)] if !filter.trim().is_empty() => Some(*id),
            _ => None,
        }
    }

    pub(crate) fn step(&self, active: usize, delta: i32) -> Option<u64> {
        let rows = self.navigation_rows();
        if rows.is_empty() || delta == 0 {
            return None;
        }
        // If filtering hid the current tab, start at its nearest visible
        // neighbour in the requested direction. Wrap at either edge.
        let start = if delta > 0 {
            rows.partition_point(|&(index, _)| index <= active) as i64 - 1
        } else {
            rows.partition_point(|&(index, _)| index < active) as i64
        };
        let pos = (start + i64::from(delta)).rem_euclid(rows.len() as i64);
        Some(rows[pos as usize].1)
    }

    /// Ctrl+1 through Ctrl+8 use zero-based slots. Ctrl+9 is the last tab.
    pub(crate) fn numbered(&self, slot: u8) -> Option<u64> {
        let rows = self.navigation_rows();
        let last = rows.len().checked_sub(1)?;
        let pos = if slot == 9 {
            last
        } else {
            usize::from(slot).min(last)
        };
        Some(rows[pos].1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_titles_keep_privacy_and_use_current_state() {
        let base = TabState {
            pinned: true,
            marked: false,
            private: false,
            active: false,
            panes: 2,
        };
        let filter = TabFilter::parse("is:pinned -is:marked panes:2+ server");
        assert!(filter.matches("Build Server", base));
        assert!(!filter.matches(
            "Build Server",
            TabState {
                marked: true,
                ..base
            }
        ));
        assert!(!filter.matches("Build Server", TabState { panes: 1, ..base }));
        assert!(!filter.matches(
            "Build Server",
            TabState {
                pinned: false,
                ..base
            }
        ));
        assert!(!filter.matches(
            "Build Server",
            TabState {
                private: true,
                ..base
            }
        ));
        let private = TabFilter::parse("is:private Private");
        assert!(private.matches(
            "secret project name",
            TabState {
                private: true,
                ..base
            }
        ));
        assert!(!TabFilter::parse("is:private secret").matches(
            "secret project name",
            TabState {
                private: true,
                ..base
            }
        ));
        assert!(TabFilter::parse("状态：置顶 -状态：标记 窗格数：2+ server")
            .matches("Build Server", base));
        assert!(TabFilter::parse("title:is:pinned").matches("is:pinned", base));
        for query in ["is:", "is:pinnd", "panes:two", "is:pinned -is:pinned"] {
            let bad = TabFilter::parse(query);
            assert!(bad.error().is_some(), "{query}");
            assert!(!bad.matches("Build Server", base));
        }
    }

    #[test]
    fn active_scope_does_not_lock_navigation_or_widen_visible_activation() {
        let scope = TabFilter::parse("is:active is:pinned");
        let mut state = TabState {
            pinned: true,
            marked: false,
            private: false,
            active: true,
            panes: 1,
        };
        assert!(scope.matches("current", state));
        state.active = false;
        assert!(!scope.matches("other", state));
        assert!(scope.navigation_matches("other", state));
        assert!(!scope.navigation_matches(
            "unpinned",
            TabState {
                pinned: false,
                ..state
            }
        ));
        let mut tabs = TabNavigation::default();
        tabs.visit(3);
        tabs.visit(1);
        tabs.refresh(Some(1), [(0, 1)].into_iter());
        tabs.set_navigation([(0, 1), (2, 3)].into_iter());
        assert_eq!(tabs.step(0, 1), Some(3));
        assert_eq!(tabs.numbered(1), Some(3));
        assert_eq!(tabs.last_used(), Some(3));
        assert_eq!(tabs.sole_match("is:active is:pinned"), Some(1));
        tabs.refresh(Some(3), [(2, 3)].into_iter());
        assert_eq!(tabs.numbered(0), Some(3));
        assert!(TabFilter::parse("-is:active").navigation_matches(
            "current",
            TabState {
                active: true,
                ..state
            }
        ));
    }

    #[test]
    fn title_filter_ignores_boundary_whitespace_and_rechecks_live_titles() {
        let matches = title_filter("  SERV  ");
        assert!(matches("Build Server"));
        assert!(!matches("Private tab"));
        assert!(!title_filter("build server")("Build nightly Server"));
        let titles = ["Build worker", "Build Server"];
        let mut tabs = TabNavigation::default();
        for (query, expected) in [(" server ", Some(2)), ("　 ", None)] {
            let visible = title_filter(query);
            tabs.refresh(
                Some(1),
                [(0, 1), (1, 2)]
                    .into_iter()
                    .filter(|(index, _)| visible(titles[*index])),
            );
            assert_eq!(tabs.sole_match(query), expected);
        }
        assert!(title_filter("　 ")("Private tab"));
    }

    #[test]
    fn history_only_includes_committed_visits_and_skips_closed_tabs() {
        let mut tabs = TabNavigation::default();
        let rows = [(0, 17), (1, 4), (2, 92)];
        tabs.visit(92);
        tabs.refresh(Some(92), rows.into_iter());
        assert_eq!(
            tabs.last_used(),
            None,
            "unvisited restored tabs have no history"
        );
        tabs.visit(4);
        tabs.visit(17);
        tabs.visit(17);
        tabs.refresh(Some(17), rows.into_iter());
        assert_eq!(tabs.last_used(), Some(4));
        tabs.forget(4);
        tabs.refresh(Some(17), [(0, 92), (1, 17)].into_iter());
        assert_eq!(tabs.last_used(), Some(92));
        tabs.visit(92);
        tabs.refresh(Some(92), [(0, 17), (1, 92)].into_iter());
        assert_eq!(tabs.last_used(), Some(17));
    }

    #[test]
    fn hiding_and_previewing_rows_preserves_the_previous_pair() {
        let mut tabs = TabNavigation::default();
        for id in [3, 8, 2] {
            tabs.visit(id);
        }
        let rows = [(0, 8), (1, 3), (2, 2)];
        tabs.refresh(Some(3), rows.into_iter());
        assert_eq!(tabs.last_used(), None);
        tabs.refresh(Some(2), rows[1..].iter().copied());
        assert_eq!(tabs.last_used(), Some(3));
        tabs.refresh(Some(2), rows.into_iter());
        assert_eq!(tabs.last_used(), Some(8));
        tabs.refresh(Some(2), std::iter::empty());
        assert_eq!(tabs.last_used(), None);
    }

    #[test]
    fn filter_activation_needs_a_query_and_exactly_one_visible_row() {
        let mut tabs = TabNavigation::default();
        tabs.refresh(Some(9), std::iter::empty());
        assert_eq!(tabs.sole_match("work"), None);
        tabs.refresh(Some(9), [(1, 9), (4, 17)].into_iter());
        assert_eq!(tabs.sole_match("work"), None);
        tabs.refresh(Some(9), [(4, 17)].into_iter());
        assert_eq!(tabs.sole_match(""), None);
        assert_eq!(tabs.sole_match("   "), None);
        assert_eq!(tabs.sole_match("work"), Some(17));
        tabs.refresh(Some(9), [(1, 9)].into_iter());
        assert_eq!(tabs.sole_match("local"), Some(9));
    }

    #[test]
    fn cycling_and_numbered_shortcuts_follow_visible_rows_in_display_order() {
        let mut tabs = TabNavigation::default();
        assert_eq!(tabs.step(1, 1), None);
        assert_eq!(tabs.numbered(0), None);
        tabs.refresh(Some(99), [(1, 8), (3, 9), (7, 2)].into_iter());
        assert_eq!(tabs.step(2, 1), Some(9));
        assert_eq!(tabs.step(2, -1), Some(8));
        assert_eq!(tabs.step(1, -1), Some(2));
        assert_eq!(tabs.step(7, 1), Some(8));
        assert_eq!(tabs.numbered(0), Some(8));
        assert_eq!(tabs.numbered(1), Some(9));
        assert_eq!(tabs.numbered(7), Some(2));
        tabs.refresh(Some(1), (0..12).map(|i| (i, i as u64)));
        assert_eq!(tabs.numbered(7), Some(7));
        assert_eq!(tabs.numbered(9), Some(11));
    }
}
