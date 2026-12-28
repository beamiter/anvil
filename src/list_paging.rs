//! Shared by the command palette and Quick Select. Indices always refer to
//! the filtered order. Bounds are sampled only for rows near this page.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ListMove {
    Up,
    Down,
    First,
    Last,
    PageUp,
    PageDown,
}

impl ListMove {
    pub(crate) fn target(
        self,
        len: usize,
        current: usize,
        page_height: impl FnOnce() -> f64,
        mut bounds: impl FnMut(usize) -> Option<(f64, f64)>,
    ) -> usize {
        let last = len.saturating_sub(1);
        let current = current.min(last);
        let forward = match self {
            Self::First => return 0,
            Self::Last => return last,
            Self::Up => return current.saturating_sub(1),
            Self::Down => return (current + 1).min(last),
            Self::PageUp => false,
            Self::PageDown => true,
        };
        if len < 2 {
            return 0;
        }
        // A filter may have just changed. Preserve the old eight-row step
        // while GTK has no usable allocation for the newly displayed rows.
        let fallback = if forward {
            current.saturating_add(8).min(last)
        } else {
            current.saturating_sub(8)
        };
        let page = page_height();
        if !page.is_finite() || page <= 1. {
            return fallback;
        }
        let mut measure = |index| {
            let (top, height) = bounds(index)?;
            (height > 0. && height.is_finite() && top.is_finite()).then_some((top, height))
        };
        let Some((top, height)) = measure(current) else {
            return fallback;
        };
        // Leave one row of overlap where possible. A single wrapped result
        // may be taller than the viewport, but a page must still advance.
        let mut next = current;
        while let Some(i) = next
            .checked_add_signed(if forward { 1 } else { -1 })
            .filter(|&i| i < len)
        {
            let Some((y, h)) = measure(i) else {
                return fallback;
            };
            let extent = if forward {
                y + h - top
            } else {
                top + height - y
            };
            if extent <= 0. {
                return fallback;
            }
            if extent > page + 0.5 && next != current {
                break;
            }
            next = i;
            if extent >= page - 0.5 {
                break;
            }
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::ListMove::*;

    #[test]
    fn paging_has_overlap_and_looks_only_at_one_page() {
        let mut calls = 0;
        let dest = PageDown.target(
            128,
            20,
            || 120.,
            |i| {
                calls += 1;
                Some((24. * i as f64, 24.))
            },
        );
        assert_eq!(dest, 24);
        assert_eq!(calls, 5);
        let up = PageUp.target(128, dest, || 120., |i| Some((24. * i as f64, 24.)));
        assert_eq!(up, 20);
    }

    #[test]
    fn variable_heights_gaps_and_tall_results_do_not_skip_rows() {
        let bounds = [(0., 22.), (26., 38.), (68., 22.), (94., 176.), (274., 20.)];
        let next = |key: super::ListMove, index| {
            key.target(bounds.len(), index, || 100., |i| Some(bounds[i]))
        };
        assert_eq!(next(PageDown, 0), 2);
        assert_eq!(next(PageUp, 2), 0);
        assert_eq!(next(PageDown, 2), 3);
        assert_eq!(next(PageDown, 3), 4);
        assert_eq!(next(PageUp, 4), 3);
        assert_eq!(next(PageUp, 3), 2);
    }

    #[test]
    fn fallback_and_edges_are_bounded_and_single_moves_skip_geometry() {
        assert_eq!(PageDown.target(12, 0, || 0., |_| None), 8);
        assert_eq!(PageUp.target(12, 10, || 120., |_| Some((0., 0.))), 2);
        assert_eq!(PageDown.target(0, 6, || panic!(), |_| panic!()), 0);
        for (key, expected) in [(Up, 2), (Down, 4), (First, 0), (Last, 9)] {
            assert_eq!(key.target(10, 3, || panic!(), |_| panic!()), expected);
        }
    }
}
