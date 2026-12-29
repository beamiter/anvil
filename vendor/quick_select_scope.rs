//! Path and property filters on a frozen Quick Select snapshot. No I/O,
//! expansion of dot components or interpretation of URL authorities.
use super::{quoted_term, Item};
use jterm_core::quick_select::{
    copy_path, local_root, path_components, unsafe_path_text, windows_path, SourceSpan,
};
use std::cell::OnceCell;

#[derive(Default)]
pub(super) struct ParentKey {
    parent: OnceCell<Box<str>>,
    path_flags: OnceCell<u16>,
}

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

/// Compile all presence predicates once per query. Opposite requirements
/// for one field intersect to an empty result, just as two scopes would.
#[derive(Default)]
pub(super) struct Presence {
    required: u16,
    excluded: u16,
}

impl Presence {
    const LINE: u16 = 1;
    const COLUMN: u16 = 2;
    const PARENT: u16 = 4;
    const SPACE: u16 = 8;
    const ABSOLUTE: u16 = 16;
    const LOCATION: u16 = 32;
    const HOST: u16 = 64;
    const PORT: u16 = 128;
    const PATH: u16 = 256;
    const NAME: u16 = 512;
    const PATH_FLAGS: u16 = Self::SPACE | Self::ABSOLUTE;

    pub(super) fn add(&mut self, name: &str, exclude: bool) -> bool {
        let bit = match name {
            "line" | "行" | "行号" => Self::LINE,
            "col" | "column" | "列" | "列号" => Self::COLUMN,
            "parent" | "父目录" => Self::PARENT,
            "space" | "空格" => Self::SPACE,
            "absolute" | "绝对路径" => Self::ABSOLUTE,
            "location" | "位置" => Self::LOCATION,
            "host" | "主机" => Self::HOST,
            "port" | "端口" => Self::PORT,
            "path" | "路径" => Self::PATH,
            "name" | "文件名" => Self::NAME,
            _ => return false,
        };
        if exclude {
            self.excluded |= bit;
        } else {
            self.required |= bit;
        }
        true
    }

    // Consult the same cached projections as the copy actions. In particular,
    // a URL anchor may have a line number but no local location. Leave each
    // projection lazy for queries that never ask about it.
    pub(super) fn matches_projections(&self, item: &Item) -> bool {
        self.accepts(Self::PATH, || item.local().is_some())
            && self.accepts(Self::NAME, || item.file_name().is_some())
            && self.accepts(Self::LOCATION, || item.local_location().is_some())
            && self.accepts(Self::HOST, || item.host().is_some())
            && self.accepts(Self::PORT, || item.endpoint().port.is_some())
    }

    fn accepts(&self, flag: u16, present: impl FnOnce() -> bool) -> bool {
        if (self.required | self.excluded) & flag == 0 {
            true
        } else if present() {
            self.excluded & flag == 0
        } else {
            self.required & flag == 0
        }
    }

    pub(super) fn needs_position(&self) -> bool {
        (self.required | self.excluded) & (Self::LINE | Self::COLUMN) != 0
    }

    pub(super) fn matches_position(&self, position: Option<SourceSpan>) -> bool {
        // Only a parsed source span counts. A URL port, timestamp or
        // malformed column must never qualify by visual resemblance.
        let present = match position {
            None => 0,
            Some(span) if span.columns.is_some() => Self::LINE | Self::COLUMN,
            Some(_) => Self::LINE,
        };
        let wanted = self.required & (Self::LINE | Self::COLUMN);
        present & wanted == wanted && present & self.excluded == 0
    }
}

impl ParentKey {
    pub(super) fn accepts(
        &self,
        filters: &[Scope],
        presence: &Presence,
        kind: &str,
        folded: &str,
    ) -> bool {
        // Only the path projection counts. Do not expand ~, resolve the
        // active directory, or treat a URL/authority as an absolute file.
        // Cache the two bits without constructing an owned parent on each edit.
        if (presence.required | presence.excluded) & Presence::PATH_FLAGS != 0 {
            let flags = *self.path_flags.get_or_init(|| {
                let Some(path) = copy_path(kind, folded) else {
                    return 0;
                };
                let mut bits = 0;
                if path.contains(' ') {
                    bits |= Presence::SPACE;
                }
                if (path.starts_with('/') && local_root(path)) || windows_path(path) {
                    bits |= Presence::ABSOLUTE;
                }
                bits
            });
            let wanted = presence.required & Presence::PATH_FLAGS;
            if flags & wanted != wanted || flags & presence.excluded != 0 {
                return false;
            }
        }
        let parent_bit = Presence::PARENT;
        if filters.is_empty() && (presence.required | presence.excluded) & parent_bit == 0 {
            return true;
        }
        let parent = self.parent.get_or_init(|| {
            copy_path(kind, folded)
                .and_then(path_components)
                .and_then(|parts| parts.parent)
                .unwrap_or_default()
                .replace('\\', "/")
                .into_boxed_str()
        });
        if parent.is_empty() {
            return presence.required & parent_bit == 0 && filters.iter().all(|f| f.exclude);
        }
        presence.excluded & parent_bit == 0
            && filters.iter().all(|f| f.matches(parent) != f.exclude)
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
    fn path_flags_are_lexical_and_do_not_change_the_export() {
        let mut picker = QuickSelect::new();
        picker.scan(r#""/work/Project A/İ.rs:7:2" "./docs/用户 甲.md:17" ~/draft.md ./local.rs:9 /opt/app.rs"#);
        picker.scan(r#""C:\My Project\b.rs(42,2)" \\server\share\main.rs https://site.org/a.rs#L7 127.0.0.1"#);
        let before = picker.copy_all();
        for (query, expected) in [
            ("has:space -has:absolute", "./docs/用户 甲.md:17"),
            (
                "有：绝对路径 有：空格 has:line",
                "/work/Project A/İ.rs:7:2\nC:\\My Project\\b.rs(42,2)",
            ),
            (
                "HAS:ABSOLUTE -有：空格",
                "/opt/app.rs\n\\\\server\\share\\main.rs",
            ),
            (
                "has:space parent:\"/work/project a\"",
                "/work/Project A/İ.rs:7:2",
            ),
            ("-has:absolute type:url", "https://site.org/a.rs#L7"),
            (
                "type:path -has:absolute -has:space",
                "~/draft.md\n./local.rs:9",
            ),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
        for query in [
            "has:space -has:space",
            "type:url has:absolute",
            "has:absolute -has:absolute",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter("-has:absolut");
        assert_eq!(picker.filter_error(), Some("Invalid property"));
        assert_eq!(picker.copy_paths(), None);
        picker.filter("");
        assert_eq!(picker.copy_all(), before);
    }

    #[test]
    fn presence_uses_only_explicit_source_positions_and_original_parents() {
        let mut picker = QuickSelect::new();
        picker.scan(
            "src/a.rs:12:3 src/b.rs:4 src/other.rs ./x.rs:0 https://example.org:443/code.rs#L8C2",
        );
        picker.scan_archive("src/sub/历史.rs#L12-L20", std::iter::empty());
        for (query, expected) in [
            (
                "has:line -has:column type:path",
                "src/b.rs:4\nsrc/sub/历史.rs#L12-L20",
            ),
            ("HAS:Col 有：父目录", "src/a.rs:12:3"),
            (
                "有：列号 -has:parent",
                "https://example.org:443/code.rs#L8C2",
            ),
            ("type:path -有：行号", "src/other.rs\n./x.rs:0"),
            (
                "tree:src 有：行 source:history line:18",
                "src/sub/历史.rs#L12-L20",
            ),
            (
                "has:parent has:parent -有：列 parent:src",
                "src/b.rs:4\nsrc/other.rs",
            ),
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            assert_eq!(picker.copy_all().as_deref(), Some(expected), "{query}");
        }
        for query in [
            "has:line -has:line",
            "has:column -has:line",
            "has:parent -has:parent",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), None, "{query}");
            assert_eq!(picker.copy_all(), None, "{query}");
        }
    }

    #[test]
    fn malformed_presence_never_widens_copy_and_quoted_words_stay_literal() {
        let mut picker = QuickSelect::new();
        picker.scan("src/a.rs:2 ./has:line https://example.org:443/file.rs");
        for query in [
            "-has:",
            "有：",
            "type:path -has:lin",
            "-有：目录",
            "has:line,column",
            "-has:parent:",
        ] {
            picker.filter(query);
            assert_eq!(picker.filter_error(), Some("Invalid property"), "{query}");
            assert_eq!(picker.copy_at(0), None);
            assert_eq!(picker.copy_json(), None);
            assert_eq!(picker.copy_all(), None);
        }
        picker.filter(r#""has:line""#);
        assert_eq!(picker.copy_all().as_deref(), Some("./has:line"));
        picker.filter("has:line");
        assert_eq!(picker.copy_all().as_deref(), Some("src/a.rs:2"));
    }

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
