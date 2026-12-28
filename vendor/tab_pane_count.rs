//! Numeric predicates over a tab's complete split layout, including zoomed panes.
#[derive(Clone, Debug, Default)]
pub(crate) struct PaneCounts {
    required: Option<(u32, u32)>,
    excluded: Vec<(u32, u32)>,
}

impl PaneCounts {
    pub(crate) fn active(&self) -> bool {
        self.required.is_some() || !self.excluded.is_empty()
    }

    pub(crate) fn add(&mut self, value: &str, positive: bool) -> Result<(), &'static str> {
        const HINT: &str = "Use panes:2, panes:2+ or panes:2-4";
        let number = |s: &str| {
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HINT);
            }
            s.parse::<u32>().ok().filter(|&n| n > 0).ok_or(HINT)
        };
        let (mut low, mut high) = if let Some(n) = value.strip_suffix('+') {
            (number(n)?, u32::MAX)
        } else if let Some((a, b)) = value.split_once('-') {
            (number(a)?, number(b)?)
        } else {
            let n = number(value)?;
            (n, n)
        };
        if low > high {
            return Err(HINT);
        }
        if positive {
            if let Some((a, b)) = self.required {
                low = low.max(a);
                high = high.min(b);
            }
            self.required = Some((low, high));
        } else {
            self.excluded.push((low, high));
        }
        Ok(())
    }

    pub(crate) fn matches(&self, panes: usize) -> bool {
        let Ok(count) = u32::try_from(panes) else {
            return false;
        };
        let includes = |(lo, hi)| lo <= count && count <= hi;
        self.required.is_none_or(includes) && !self.excluded.iter().copied().any(includes)
    }
}

#[cfg(test)]
mod tests {
    use super::PaneCounts;

    #[test]
    fn positive_ranges_intersect_and_negative_ranges_subtract() {
        let mut c = PaneCounts::default();
        assert!(!c.active());
        c.add("2+", true).unwrap();
        c.add("1-8", true).unwrap();
        c.add("3-5", false).unwrap();
        c.add("7", false).unwrap();
        assert_eq!(
            (1..=10).filter(|&n| c.matches(n)).collect::<Vec<_>>(),
            [2, 6, 8]
        );
        c.add("9", true).unwrap();
        assert!(!(1..=10).any(|n| c.matches(n)));
    }

    #[test]
    fn invalid_counts_do_not_weaken_exclusions() {
        for token in [
            "",
            "-",
            "-2",
            "0",
            "0+",
            "0-2",
            "4-2",
            "2-",
            "1-2-3",
            "+2",
            "2.5",
            "2++",
            "２",
            "2-3+",
            "4294967296",
        ] {
            let mut c = PaneCounts::default();
            assert!(c.add(token, false).is_err(), "{token}");
            assert!(!c.active());
        }
        let mut c = PaneCounts::default();
        c.add("4294967295", true).unwrap();
        assert!(c.matches(u32::MAX as usize));
    }
}
