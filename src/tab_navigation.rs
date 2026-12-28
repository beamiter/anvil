//! Window-local tab navigation. History contains stable IDs only. The tab
//! strip supplies the exact visible order, including gaps left by filtering.

/// The visible title remains the only search source, including private labels.
/// Normalize the query consistently for filtering and live title changes.
pub(crate) fn title_filter(query: &str) -> impl Fn(&str) -> bool {
    let query = query.trim().to_lowercase();
    move |title| query.is_empty() || title.to_lowercase().contains(&query)
}

#[derive(Default)]
pub(crate) struct TabNavigation {
    visits: Vec<u64>,
    visible: Vec<(usize, u64)>,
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
        self.visible.clear();
        self.visible.extend(rows);
    }

    pub(crate) fn last_used(&self) -> Option<u64> {
        // Hovering over a drop target only previews it. Keep the original
        // pair intact until the user commits or cancels the drag.
        if self.visits.last().copied() != self.active || self.visits.len() < 2 {
            return None;
        }
        let visible: std::collections::HashSet<_> =
            self.visible.iter().map(|&(_, id)| id).collect();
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
        if self.visible.is_empty() || delta == 0 {
            return None;
        }
        // If filtering hid the current tab, start at its nearest visible
        // neighbour in the requested direction. Wrap at either edge.
        let start = if delta > 0 {
            self.visible.partition_point(|&(index, _)| index <= active) as i64 - 1
        } else {
            self.visible.partition_point(|&(index, _)| index < active) as i64
        };
        let pos = (start + i64::from(delta)).rem_euclid(self.visible.len() as i64);
        Some(self.visible[pos as usize].1)
    }

    /// Ctrl+1 through Ctrl+8 use zero-based slots. Ctrl+9 is the last tab.
    pub(crate) fn numbered(&self, slot: u8) -> Option<u64> {
        let last = self.visible.len().checked_sub(1)?;
        let pos = if slot == 9 {
            last
        } else {
            usize::from(slot).min(last)
        };
        Some(self.visible[pos].1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
