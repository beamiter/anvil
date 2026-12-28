//! Complete directory filters on a frozen Quick Select snapshot. No I/O,
//! expansion of dot components or interpretation of URL authorities.
use super::quoted_term;
use jterm_core::quick_select::{copy_path, path_components, unsafe_path_text};
use std::cell::OnceCell;

#[derive(Default)]
pub(super) struct ParentKey(OnceCell<Box<str>>);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Scope {
    tree: bool,
    exclude: bool,
    key: String,
}

pub(super) fn is_scope(field: &str) -> bool {
    field.eq_ignore_ascii_case("parent")
        || field.eq_ignore_ascii_case("tree")
        || matches!(field, "父目录" | "目录树")
}

impl Scope {
    pub(super) fn parse<'a>(
        field: &str,
        list: &'a str,
        input: &'a str,
        rest: &mut &'a str,
        exclude: bool,
    ) -> Option<Self> {
        let pattern = if list.starts_with(['"', '“', '「', '『']) {
            let (pattern, tail) = quoted_term(input)?;
            *rest = tail;
            pattern
        } else {
            list
        };
        if pattern.is_empty()
            || unsafe_path_text(pattern)
            || pattern.contains(['"', '“', '”', '「', '」', '『', '』'])
        {
            return None;
        }
        Some(Self {
            tree: matches!(field, "tree" | "目录树"),
            exclude,
            key: directory_path(pattern)?,
        })
    }

    fn matches(&self, parent: &str) -> bool {
        if !self.tree {
            return parent == self.key;
        }
        if self.key == "/" {
            return parent.starts_with('/') && !parent.starts_with("//");
        }
        parent
            .strip_prefix(&self.key)
            .is_some_and(|tail| tail.is_empty() || self.key.ends_with('/') || tail.starts_with('/'))
    }
}

impl ParentKey {
    pub(super) fn accepts(&self, filters: &[Scope], kind: &str, folded: &str) -> bool {
        if filters.is_empty() {
            return true;
        }
        let parent = self.0.get_or_init(|| {
            copy_path(kind, folded)
                .and_then(path_components)
                .and_then(|parts| parts.parent)
                .unwrap_or_default()
                .replace('\\', "/")
                .into_boxed_str()
        });
        filters.iter().all(|f| f.matches(parent) != f.exclude)
    }
}

// Unlike dir:, these compare the complete parent from Copy directories.
// Keep roots distinct and leave literal "." and ".." components untouched.
fn directory_path(pattern: &str) -> Option<String> {
    let mut path = pattern.replace('\\', "/");
    if path == "/" || matches!(path.as_bytes(), [b'a'..=b'z', b':', b'/']) {
        return Some(path);
    }
    if path.ends_with('/') {
        path.pop();
    }
    let components = if let Some(unc) = path.strip_prefix("//") {
        let (host, share) = unc.split_once('/')?;
        if matches!(share.split('/').next()?, "." | "..")
            || matches!(host, "." | "..")
            || host.contains([':', ' '])
        {
            return None;
        }
        unc
    } else {
        path.strip_prefix('/').unwrap_or(&path)
    };
    if path.contains(['*', '?'])
        || components.split('/').any(str::is_empty)
        || matches!(path.as_bytes(), [b'a'..=b'z', b':', ..] if !path[2..].starts_with('/'))
    {
        return None;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::super::QuickSelect;

    #[test]
    fn explicit_parent_and_subtree_are_literal_and_boundary_aware() {
        let mut picker = QuickSelect::new();
        picker.scan("src/a.rs:7:2 src/ui/b.rs#L8 src-old/b.rs ./src/c.rs https://example.org/src/d.rs /root.rs");
        picker.scan_archive("src/历史/e.rs:9", std::iter::empty());
        for (query, expected) in [
            ("PARENT:Src/ line:7 col:2", "src/a.rs:7:2"),
            ("tree:src -parent:src -目录树：src/历史", "src/ui/b.rs#L8"),
            ("目录树：src -source:grid", "src/历史/e.rs:9"),
            ("父目录：./src", "./src/c.rs"),
            ("tree:/", "/root.rs"),
            ("-tree:src type:url", "https://example.org/src/d.rs"),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
    }

    #[test]
    fn directory_scopes_preserve_spelling_and_reject_partial_exclusions() {
        let mut picker = QuickSelect::new();
        picker.scan(r#""C:\My Project\İtem.rs:8" src/a.rs"#);
        picker.filter(r#"tree:"c:/my project" ext:rs"#);
        assert_eq!(
            picker.copy_all().as_deref(),
            Some(r"C:\My Project\İtem.rs:8")
        );
        for query in [
            "-tree:",
            "-父目录：『src",
            "tree:src//ui",
            "-tree://host",
            "-tree://host/..",
            "parent:c:",
            "-tree:src/*",
            "-tree:https://host/src",
        ] {
            picker.filter(query);
            assert!(picker.filter_error().is_some(), "{query}");
            assert!(picker.copy_all().is_none(), "{query}");
            assert!(picker.copy_json().is_none(), "{query}");
        }
        picker.filter("parent:src");
        assert_eq!(picker.copy_all().as_deref(), Some("src/a.rs"));
    }
}
