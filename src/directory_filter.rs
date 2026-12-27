//! A literal substring of the recorded working directory. No path resolution,
//! expansion or I/O. The query is prepared once per scan, never per record.
use memchr::memmem::Finder;
use std::sync::Arc;

pub(crate) const DIRECTORY_FILTER_LIMIT: usize = 512;
pub(crate) const DIRECTORY_FILTER_ERROR: &str =
    "Enter part of a folder name or path on one line (up to 512 characters). Spaces are literal. Remove control or invisible characters.";

#[derive(Clone)]
pub(crate) struct DirectoryFilter(Arc<Finder<'static>>);

// The search term may itself identify a private directory. Keep it out of
// diagnostics, including when this matcher is nested in an export selection.
impl std::fmt::Debug for DirectoryFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryFilter").finish_non_exhaustive()
    }
}

impl DirectoryFilter {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.chars().nth(DIRECTORY_FILTER_LIMIT).is_some()
            || text.trim().is_empty()
            || text.chars().any(|ch| {
                ch.is_control()
                    || jterm_core::review_input::is_terminal_visual_spoofing_character(ch)
            })
        {
            return None;
        }
        Some(Self(Arc::new(Finder::new(text).into_owned())))
    }

    pub(crate) fn matches(&self, cwd: Option<&str>) -> bool {
        cwd.is_some_and(|path| self.0.find(path.as_bytes()).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_matching_keeps_original_case_spaces_and_unicode() {
        let filter = DirectoryFilter::parse("项目 甲").unwrap();
        assert!(filter.matches(Some("/work/项目 甲/build")));
        assert!(!filter.matches(Some("/work/项目甲")));
        assert!(!filter.matches(None));
        assert!(!filter.matches(Some("")));
        assert!(!format!("{filter:?}").contains("项目 甲"));
        for (needle, path) in [
            ("Project", "/work/project"),
            (" Project ", "/work/Project"),
            ("~/src", "/home/user/src"),
            ("*.rs", "/src/main.rs"),
            ("a/../b", "/b"),
            ("é", "/work/e\u{301}"),
        ] {
            let filter = DirectoryFilter::parse(needle).unwrap();
            assert!(!filter.matches(Some(path)), "{needle}");
            assert!(filter.matches(Some(needle)), "{needle}");
        }
    }

    #[test]
    fn invalid_directory_queries_never_fall_back_to_a_shorter_string() {
        for invalid in [
            "",
            "   ",
            "/tmp\nmore",
            "/tmp\r",
            "a\tb",
            "src\0",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{fff9}b",
            "\u{00a0}",
        ] {
            assert!(DirectoryFilter::parse(invalid).is_none(), "{invalid:?}");
        }
        let limit = "界".repeat(DIRECTORY_FILTER_LIMIT);
        assert!(DirectoryFilter::parse(&limit)
            .unwrap()
            .matches(Some(&limit)));
        assert!(DirectoryFilter::parse(&format!("{limit}a")).is_none());
        assert!(DIRECTORY_FILTER_ERROR.contains(&DIRECTORY_FILTER_LIMIT.to_string()));
    }
}
