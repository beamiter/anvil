//! Parse leading filters once per edit, without reading a shell title.
//! Callers supply only display labels and keep their native title matching.
#[path = "tab_pane_count.rs"]
mod tab_pane_count;

const PINNED: u8 = 1;
const MARKED: u8 = 2;
const PRIVATE: u8 = 4;
const ACTIVE: u8 = 8;
const SPLIT: u8 = 16;

#[derive(Clone, Debug, Default)]
pub(crate) struct TabScope<'a> {
    required: u8,
    excluded: u8,
    counts: tab_pane_count::PaneCounts,
    pub title: &'a str,
}

impl<'a> TabScope<'a> {
    pub fn parse(query: &'a str) -> Result<Self, &'static str> {
        if query.len() > 4096
            || query.chars().any(|c| {
                c.is_control()
                    || c == '\u{fffd}'
                    || matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
        {
            return Err("Query too long or contains unsupported characters");
        }
        let mut scope = Self::default();
        let mut rest = query.trim();
        while !rest.is_empty() {
            let (token, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let Some((field, value)) = token.split_once([':', '：']) else {
                break;
            };
            if field.eq_ignore_ascii_case("title") || field == "标题" {
                rest = rest[token.len() - value.len()..].trim_start();
                if rest.is_empty() {
                    return Err("Enter a tab title");
                }
                break;
            }
            let (key, positive) = field
                .strip_prefix('-')
                .map_or((field, true), |s| (s, false));
            if key.eq_ignore_ascii_case("panes") || key == "窗格数" {
                scope.counts.add(value, positive)?;
            } else if key.eq_ignore_ascii_case("is") || key == "状态" {
                let flag = match value.to_ascii_lowercase().as_str() {
                    "pinned" | "置顶" => PINNED,
                    "marked" | "标记" => MARKED,
                    "private" | "私密" | "隐藏标题" => PRIVATE,
                    "active" | "current" | "当前" => ACTIVE,
                    "split" | "分屏" => SPLIT,
                    _ => return Err("Use is:pinned, marked, private, active or split"),
                };
                if positive {
                    scope.required |= flag;
                } else {
                    scope.excluded |= flag;
                }
                if scope.required & scope.excluded != 0 {
                    return Err("Conflicting tab filters");
                }
            } else {
                break;
            }
            rest = tail.trim_start();
        }
        scope.title = rest;
        Ok(scope)
    }

    pub fn matches(
        &self,
        pinned: bool,
        marked: bool,
        private: bool,
        active: bool,
        panes: usize,
    ) -> bool {
        let flags = (pinned as u8 * PINNED)
            | (marked as u8 * MARKED)
            | (private as u8 * PRIVATE)
            | (active as u8 * ACTIVE)
            | ((panes > 1) as u8 * SPLIT);
        flags & self.required == self.required
            && flags & self.excluded == 0
            && (!self.counts.active() || self.counts.matches(panes))
    }

    /// Drop the borrowed suffix after the host folds the display title.
    pub fn state_only(self) -> TabScope<'static> {
        TabScope {
            required: self.required,
            excluded: self.excluded,
            counts: self.counts,
            title: "",
        }
    }

    pub fn has_filters(&self) -> bool {
        self.required | self.excluded != 0 || self.counts.active()
    }

    pub fn needs_panes(&self) -> bool {
        (self.required | self.excluded) & SPLIT != 0 || self.counts.active()
    }

    pub fn needs_active(&self) -> bool {
        (self.required | self.excluded) & ACTIVE != 0
    }

    pub fn needs_private(&self) -> bool {
        (self.required | self.excluded) & PRIVATE != 0
    }
}

#[cfg(test)]
mod tests {
    use super::TabScope;
    #[test]
    fn leading_filters_compose_and_preserve_the_title_suffix() {
        let q = TabScope::parse(
            " 状态：置顶　IS:Split -is:active 窗格数：2-4 -panes:3 -状态:私密  Build is:bad  ",
        )
        .unwrap();
        assert_eq!(q.title, "Build is:bad");
        assert!(q.needs_active() && q.needs_panes() && q.needs_private() && q.has_filters());
        assert!(q.matches(true, false, false, false, 2));
        assert!(q.matches(true, true, false, false, 4));
        assert!(!q.matches(true, false, false, false, 3));
        assert!(!q.matches(true, false, false, true, 2));
        assert!(!q.matches(true, false, true, false, 2));
        assert!(!q.matches(false, false, false, false, 2));
        assert!(!q.matches(true, false, false, false, 5));
        assert!(TabScope::parse("is:current 状态：标记 panes:1")
            .unwrap()
            .matches(false, true, false, true, 1));
    }
    #[test]
    fn literal_titles_and_invalid_filters_are_distinct() {
        for (query, want) in [
            ("ssh:work", "ssh:work"),
            ("title:is:split", "is:split"),
            ("标题： 窗格数：2  B", "窗格数：2  B"),
            ("  My build  ", "My build"),
        ] {
            let q = TabScope::parse(query).unwrap();
            assert_eq!(q.title, want);
            assert!(!q.has_filters());
        }
        for query in [
            "is:",
            "-状态：",
            "is:pin",
            "panes:0",
            "-panes:3-2",
            "is:pinned -状态：置顶",
            "is:active -is:current",
            "title: ",
            "is:split\nTitle",
            "a\u{202e}b",
        ] {
            assert!(TabScope::parse(query).is_err(), "{query}");
        }
        assert!(TabScope::parse(&"x".repeat(4097)).is_err());
    }
}
