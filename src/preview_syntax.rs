//! Inert, zero-dependency syntax tokenizer, document outline extractor, and
//! bounded Markdown parser for read-only file previews.

use std::ops::Range;
use std::path::Path;

pub(crate) const MAX_MARKDOWN_BLOCKS: usize = 512;
pub(crate) const MAX_OUTLINE_ITEMS: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Plain,
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Go,
    C,
    Java,
    Kotlin,
    Ruby,
    Swift,
    Lua,
    Zig,
    Shell,
    Json,
    Toml,
    Yaml,
    Css,
    Markup,
    Markdown,
    Sql,
    Diff,
    Proto,
    GraphQl,
}

fn strip_location_suffix(name: &str) -> &str {
    let mut rest = name;
    for _ in 0..2 {
        if let Some((prefix, tail)) = rest.rsplit_once(':') {
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                rest = prefix;
                continue;
            }
        }
        break;
    }
    rest
}

fn effective_ext(path: &Path) -> String {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let clean = strip_location_suffix(name);
    clean
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

impl Language {
    pub fn detect(path: &Path) -> Self {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let clean = strip_location_suffix(name);
        let lower = clean.to_ascii_lowercase();
        if lower == "dockerfile" || lower.starts_with("dockerfile.") {
            return Self::Shell;
        }
        if lower == "makefile" || lower == "gnumakefile" {
            return Self::Shell;
        }
        match effective_ext(path).as_str() {
            "rs" => Self::Rust,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "py" | "pyi" => Self::Python,
            "go" => Self::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Self::C,
            "java" => Self::Java,
            "kt" | "kts" => Self::Kotlin,
            "rb" => Self::Ruby,
            "swift" => Self::Swift,
            "lua" => Self::Lua,
            "zig" => Self::Zig,
            "sh" | "bash" | "zsh" | "fish" | "nix" => Self::Shell,
            "json" | "jsonc" => Self::Json,
            "toml" | "ini" | "conf" | "cfg" => Self::Toml,
            "yml" | "yaml" => Self::Yaml,
            "css" | "scss" | "less" => Self::Css,
            "html" | "htm" | "xml" | "svg" => Self::Markup,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "sql" => Self::Sql,
            "diff" | "patch" => Self::Diff,
            "proto" => Self::Proto,
            "graphql" | "gql" => Self::GraphQl,
            _ => Self::Plain,
        }
    }

    pub fn from_fence_tag(tag: &str) -> Option<Self> {
        let key = tag
            .trim()
            .split(|c: char| c.is_whitespace() || c == '{' || c == ',')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let lang = match key.as_str() {
            "rs" | "rust" => Self::Rust,
            "js" | "mjs" | "cjs" | "jsx" | "javascript" => Self::JavaScript,
            "ts" | "tsx" | "mts" | "cts" | "typescript" => Self::TypeScript,
            "py" | "pyi" | "python" => Self::Python,
            "go" | "golang" => Self::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "c++" | "hpp" => Self::C,
            "java" => Self::Java,
            "kt" | "kts" | "kotlin" => Self::Kotlin,
            "rb" | "ruby" => Self::Ruby,
            "swift" => Self::Swift,
            "lua" => Self::Lua,
            "zig" => Self::Zig,
            "sh" | "bash" | "zsh" | "fish" | "shell" | "shellscript" | "console" | "nix"
            | "dockerfile" | "makefile" => Self::Shell,
            "json" | "jsonc" => Self::Json,
            "toml" | "ini" | "conf" => Self::Toml,
            "yml" | "yaml" => Self::Yaml,
            "css" | "scss" | "less" => Self::Css,
            "html" | "htm" | "xml" | "svg" => Self::Markup,
            "sql" => Self::Sql,
            "diff" | "patch" => Self::Diff,
            "proto" | "protobuf" => Self::Proto,
            "graphql" | "gql" => Self::GraphQl,
            _ => return None,
        };
        Some(lang)
    }

    pub fn label(self, path: &Path) -> &'static str {
        let ext = effective_ext(path);
        match (self, ext.as_str()) {
            (Self::Rust, _) => "Rust",
            (Self::TypeScript, "tsx") => "TSX",
            (Self::TypeScript, _) => "TypeScript",
            (Self::JavaScript, "jsx") => "JSX",
            (Self::JavaScript, _) => "JavaScript",
            (Self::Python, _) => "Python",
            (Self::Go, _) => "Go",
            (Self::C, "c") => "C",
            (Self::C, "h" | "hpp" | "hh") => "C/C++ Header",
            (Self::C, _) => "C++",
            (Self::Java, _) => "Java",
            (Self::Kotlin, _) => "Kotlin",
            (Self::Ruby, _) => "Ruby",
            (Self::Swift, _) => "Swift",
            (Self::Lua, _) => "Lua",
            (Self::Zig, _) => "Zig",
            (Self::Shell, "nix") => "Nix",
            (Self::Shell, "fish") => "Fish",
            (Self::Shell, _) => {
                let name =
                    strip_location_suffix(path.file_name().and_then(|s| s.to_str()).unwrap_or(""));
                if name.eq_ignore_ascii_case("dockerfile")
                    || name.to_ascii_lowercase().starts_with("dockerfile.")
                {
                    "Dockerfile"
                } else if name.eq_ignore_ascii_case("makefile")
                    || name.eq_ignore_ascii_case("gnumakefile")
                {
                    "Makefile"
                } else {
                    "Shell"
                }
            }
            (Self::Json, "jsonc") => "JSONC",
            (Self::Json, _) => "JSON",
            (Self::Toml, "ini") => "INI",
            (Self::Toml, "conf" | "cfg") => "Config",
            (Self::Toml, _) => "TOML",
            (Self::Yaml, _) => "YAML",
            (Self::Css, "scss") => "SCSS",
            (Self::Css, "less") => "LESS",
            (Self::Css, _) => "CSS",
            (Self::Markup, "svg") => "SVG",
            (Self::Markup, "xml") => "XML",
            (Self::Markup, _) => "HTML",
            (Self::Markdown, "mdx") => "MDX",
            (Self::Markdown, _) => "Markdown",
            (Self::Sql, _) => "SQL",
            (Self::Diff, "patch") => "Patch",
            (Self::Diff, _) => "Diff",
            (Self::Proto, _) => "Protobuf",
            (Self::GraphQl, _) => "GraphQL",
            (Self::Plain, "csv") => "CSV",
            (Self::Plain, "tsv") => "TSV",
            (Self::Plain, "log") => "Log",
            (Self::Plain, _) => "Text",
        }
    }

    pub fn is_markdown(self) -> bool {
        matches!(self, Self::Markdown)
    }

    fn line_comment(self) -> Option<&'static str> {
        match self {
            Self::Rust
            | Self::JavaScript
            | Self::TypeScript
            | Self::Go
            | Self::C
            | Self::Java
            | Self::Kotlin
            | Self::Swift
            | Self::Zig
            | Self::Proto => Some("//"),
            Self::Python | Self::Ruby | Self::Shell | Self::Toml | Self::Yaml | Self::GraphQl => {
                Some("#")
            }
            Self::Sql | Self::Lua => Some("--"),
            _ => None,
        }
    }

    fn block_comment(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Rust
            | Self::JavaScript
            | Self::TypeScript
            | Self::Go
            | Self::C
            | Self::Java
            | Self::Kotlin
            | Self::Swift
            | Self::Css
            | Self::Sql
            | Self::Proto => Some(("/*", "*/")),
            Self::Lua => Some(("--[[", "]]")),
            Self::Markup => Some(("<!--", "-->")),
            _ => None,
        }
    }

    fn supports_nested_block_comment(self) -> bool {
        matches!(self, Self::Rust | Self::Kotlin | Self::Swift)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenKind {
    Keyword,
    Type,
    String,
    Number,
    Comment,
    Meta,
    Deleted,
}

impl TokenKind {
    #[allow(dead_code)]
    pub const ALL: [Self; 7] = [
        Self::Keyword,
        Self::Type,
        Self::String,
        Self::Number,
        Self::Comment,
        Self::Meta,
        Self::Deleted,
    ];

    #[allow(dead_code)]
    pub fn rgb(self) -> [u8; 3] {
        self.rgb_for_theme(false)
    }

    pub fn rgb_for_theme(self, light: bool) -> [u8; 3] {
        if light {
            match self {
                Self::Keyword => [37, 99, 235],   // crisp cobalt blue
                Self::Type => [14, 116, 144],     // deep teal
                Self::String => [22, 128, 61],    // forest green
                Self::Number => [194, 65, 12],    // burnt amber
                Self::Comment => [100, 116, 139], // slate grey
                Self::Meta => [124, 58, 237],     // royal violet
                Self::Deleted => [220, 38, 38],   // crimson red
            }
        } else {
            match self {
                Self::Keyword => [122, 162, 247], // soft indigo-blue
                Self::Type => [125, 207, 255],    // ice cyan
                Self::String => [158, 206, 106],  // muted emerald
                Self::Number => [255, 158, 100],  // warm amber
                Self::Comment => [122, 134, 154], // slate grey
                Self::Meta => [187, 154, 247],    // lavender violet
                Self::Deleted => [247, 118, 142], // coral rose
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TokenSpan {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MultilineString {
    PythonDouble,
    PythonSingle,
    Backtick,
    RustRaw(u8),
}

/// Cross-line lexer state so virtualized renderers can highlight any single
/// line with accurate block comments, docstrings, raw strings, and fenced code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LineLexState {
    block_depth: u8,
    multiline_string: Option<MultilineString>,
    fence: Option<(char, u8, Option<Language>)>,
}

/// Precomputes the entry `LineLexState` for every line in `lines` in one linear pass.
#[allow(dead_code)]
pub(crate) fn precompute_line_states<'a>(
    lines: impl Iterator<Item = &'a str>,
    lang: Language,
) -> Vec<LineLexState> {
    if matches!(lang, Language::Plain | Language::Diff) {
        return Vec::new();
    }
    let mut state = LineLexState::default();
    let mut states = Vec::new();
    for line in lines {
        states.push(state);
        let _ = tokenize_line_stateful(line, lang, &mut state);
    }
    states
}

pub(crate) fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_part(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

fn is_line_lead_indent(bytes: &[u8], i: usize) -> bool {
    bytes[..i].iter().all(|b| *b == b' ' || *b == b'\t')
}

fn is_keyword(lang: Language, word: &str) -> bool {
    match lang {
        Language::Rust => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "dyn"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
        ),
        Language::JavaScript | Language::TypeScript => matches!(
            word,
            "as" | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "const"
                | "continue"
                | "debugger"
                | "default"
                | "delete"
                | "do"
                | "else"
                | "enum"
                | "export"
                | "extends"
                | "false"
                | "finally"
                | "for"
                | "from"
                | "function"
                | "get"
                | "if"
                | "implements"
                | "import"
                | "in"
                | "instanceof"
                | "interface"
                | "let"
                | "new"
                | "null"
                | "of"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
                | "set"
                | "static"
                | "super"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "type"
                | "typeof"
                | "undefined"
                | "var"
                | "void"
                | "while"
                | "with"
                | "yield"
        ),
        Language::Python => matches!(
            word,
            "and"
                | "as"
                | "assert"
                | "async"
                | "await"
                | "break"
                | "case"
                | "class"
                | "continue"
                | "def"
                | "del"
                | "elif"
                | "else"
                | "except"
                | "False"
                | "finally"
                | "for"
                | "from"
                | "global"
                | "if"
                | "import"
                | "in"
                | "is"
                | "lambda"
                | "match"
                | "None"
                | "nonlocal"
                | "not"
                | "or"
                | "pass"
                | "raise"
                | "return"
                | "True"
                | "try"
                | "while"
                | "with"
                | "yield"
        ),
        Language::Go => matches!(
            word,
            "break"
                | "case"
                | "chan"
                | "const"
                | "continue"
                | "default"
                | "defer"
                | "else"
                | "fallthrough"
                | "false"
                | "for"
                | "func"
                | "go"
                | "goto"
                | "if"
                | "import"
                | "interface"
                | "iota"
                | "map"
                | "nil"
                | "package"
                | "range"
                | "return"
                | "select"
                | "struct"
                | "switch"
                | "true"
                | "type"
                | "var"
        ),
        Language::C => matches!(
            word,
            "auto"
                | "bool"
                | "break"
                | "case"
                | "catch"
                | "char"
                | "class"
                | "const"
                | "constexpr"
                | "continue"
                | "default"
                | "delete"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "explicit"
                | "extern"
                | "false"
                | "float"
                | "for"
                | "friend"
                | "goto"
                | "if"
                | "inline"
                | "int"
                | "long"
                | "mutable"
                | "namespace"
                | "new"
                | "noexcept"
                | "nullptr"
                | "operator"
                | "private"
                | "protected"
                | "public"
                | "register"
                | "return"
                | "short"
                | "signed"
                | "sizeof"
                | "static"
                | "struct"
                | "switch"
                | "template"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typedef"
                | "typename"
                | "union"
                | "unsigned"
                | "using"
                | "virtual"
                | "void"
                | "volatile"
                | "while"
        ),
        Language::Java => matches!(
            word,
            "abstract"
                | "assert"
                | "boolean"
                | "break"
                | "byte"
                | "case"
                | "catch"
                | "char"
                | "class"
                | "const"
                | "continue"
                | "default"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "extends"
                | "false"
                | "final"
                | "finally"
                | "float"
                | "for"
                | "if"
                | "implements"
                | "import"
                | "instanceof"
                | "int"
                | "interface"
                | "long"
                | "native"
                | "new"
                | "null"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "record"
                | "return"
                | "sealed"
                | "short"
                | "static"
                | "super"
                | "switch"
                | "synchronized"
                | "this"
                | "throw"
                | "throws"
                | "transient"
                | "true"
                | "try"
                | "var"
                | "void"
                | "volatile"
                | "while"
                | "yield"
        ),
        Language::Kotlin => matches!(
            word,
            "abstract"
                | "as"
                | "break"
                | "by"
                | "catch"
                | "class"
                | "companion"
                | "const"
                | "constructor"
                | "continue"
                | "data"
                | "do"
                | "else"
                | "enum"
                | "false"
                | "final"
                | "finally"
                | "for"
                | "fun"
                | "if"
                | "import"
                | "in"
                | "init"
                | "inline"
                | "interface"
                | "internal"
                | "is"
                | "lateinit"
                | "null"
                | "object"
                | "open"
                | "operator"
                | "override"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "return"
                | "sealed"
                | "super"
                | "suspend"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typealias"
                | "val"
                | "var"
                | "when"
                | "where"
                | "while"
        ),
        Language::Ruby => matches!(
            word,
            "alias"
                | "and"
                | "begin"
                | "break"
                | "case"
                | "class"
                | "def"
                | "do"
                | "else"
                | "elsif"
                | "end"
                | "ensure"
                | "false"
                | "for"
                | "if"
                | "in"
                | "module"
                | "next"
                | "nil"
                | "not"
                | "or"
                | "redo"
                | "rescue"
                | "retry"
                | "return"
                | "self"
                | "super"
                | "then"
                | "true"
                | "undef"
                | "unless"
                | "until"
                | "when"
                | "while"
                | "yield"
                | "require"
                | "require_relative"
                | "include"
                | "extend"
        ),
        Language::Swift => matches!(
            word,
            "actor"
                | "any"
                | "as"
                | "async"
                | "await"
                | "break"
                | "case"
                | "catch"
                | "class"
                | "continue"
                | "default"
                | "defer"
                | "deinit"
                | "do"
                | "else"
                | "enum"
                | "extension"
                | "fallthrough"
                | "false"
                | "fileprivate"
                | "for"
                | "func"
                | "guard"
                | "if"
                | "import"
                | "in"
                | "init"
                | "inout"
                | "internal"
                | "is"
                | "let"
                | "mutating"
                | "nil"
                | "open"
                | "operator"
                | "override"
                | "private"
                | "protocol"
                | "public"
                | "repeat"
                | "return"
                | "self"
                | "Self"
                | "some"
                | "static"
                | "struct"
                | "subscript"
                | "super"
                | "switch"
                | "throw"
                | "throws"
                | "true"
                | "try"
                | "typealias"
                | "var"
                | "where"
                | "while"
        ),
        Language::Lua => matches!(
            word,
            "and"
                | "break"
                | "do"
                | "else"
                | "elseif"
                | "end"
                | "false"
                | "for"
                | "function"
                | "goto"
                | "if"
                | "in"
                | "local"
                | "nil"
                | "not"
                | "or"
                | "repeat"
                | "return"
                | "then"
                | "true"
                | "until"
                | "while"
        ),
        Language::Zig => matches!(
            word,
            "align"
                | "allowzero"
                | "and"
                | "anytype"
                | "asm"
                | "async"
                | "await"
                | "break"
                | "catch"
                | "comptime"
                | "const"
                | "continue"
                | "defer"
                | "else"
                | "enum"
                | "errdefer"
                | "error"
                | "export"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "inline"
                | "noalias"
                | "null"
                | "opaque"
                | "or"
                | "orelse"
                | "packed"
                | "pub"
                | "resume"
                | "return"
                | "struct"
                | "suspend"
                | "switch"
                | "test"
                | "true"
                | "try"
                | "undefined"
                | "union"
                | "unreachable"
                | "var"
                | "volatile"
                | "while"
        ),
        Language::Shell => matches!(
            word,
            "case"
                | "do"
                | "done"
                | "elif"
                | "else"
                | "esac"
                | "export"
                | "fi"
                | "for"
                | "function"
                | "if"
                | "in"
                | "local"
                | "readonly"
                | "return"
                | "select"
                | "then"
                | "until"
                | "while"
                | "true"
                | "false"
                | "let"
                | "with"
                | "inherit"
                | "set"
                | "unset"
                | "source"
        ),
        Language::Sql => {
            let lower = word.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "select"
                    | "from"
                    | "where"
                    | "insert"
                    | "into"
                    | "values"
                    | "update"
                    | "set"
                    | "delete"
                    | "create"
                    | "table"
                    | "drop"
                    | "alter"
                    | "index"
                    | "join"
                    | "left"
                    | "right"
                    | "inner"
                    | "outer"
                    | "on"
                    | "as"
                    | "and"
                    | "or"
                    | "not"
                    | "null"
                    | "is"
                    | "in"
                    | "order"
                    | "by"
                    | "group"
                    | "having"
                    | "limit"
                    | "offset"
                    | "distinct"
                    | "union"
                    | "all"
                    | "case"
                    | "when"
                    | "then"
                    | "else"
                    | "end"
                    | "primary"
                    | "key"
                    | "foreign"
                    | "references"
                    | "default"
                    | "true"
                    | "false"
                    | "with"
                    | "returning"
                    | "exists"
                    | "between"
                    | "like"
                    | "desc"
                    | "asc"
            )
        }
        Language::Proto => matches!(
            word,
            "syntax"
                | "edition"
                | "package"
                | "import"
                | "public"
                | "weak"
                | "option"
                | "message"
                | "enum"
                | "service"
                | "rpc"
                | "returns"
                | "stream"
                | "oneof"
                | "map"
                | "reserved"
                | "extensions"
                | "extend"
                | "repeated"
                | "optional"
                | "required"
                | "true"
                | "false"
        ),
        Language::GraphQl => matches!(
            word,
            "query"
                | "mutation"
                | "subscription"
                | "fragment"
                | "on"
                | "type"
                | "interface"
                | "union"
                | "enum"
                | "input"
                | "scalar"
                | "extend"
                | "implements"
                | "directive"
                | "schema"
                | "repeatable"
                | "true"
                | "false"
                | "null"
        ),
        _ => false,
    }
}

fn can_start_js_regex(bytes: &[u8], i: usize) -> bool {
    let mut k = i;
    while k > 0 && matches!(bytes[k - 1], b' ' | b'\t') {
        k -= 1;
    }
    if k == 0 {
        return true;
    }
    let prev = bytes[k - 1];
    if matches!(
        prev,
        b'(' | b'['
            | b'{'
            | b'='
            | b','
            | b':'
            | b';'
            | b'!'
            | b'?'
            | b'&'
            | b'|'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'^'
            | b'~'
    ) {
        return true;
    }
    if is_ident_part(prev) {
        let mut start = k - 1;
        while start > 0 && is_ident_part(bytes[start - 1]) {
            start -= 1;
        }
        let word = std::str::from_utf8(&bytes[start..k]).unwrap_or("");
        return matches!(
            word,
            "return" | "case" | "throw" | "typeof" | "void" | "in" | "of"
        );
    }
    false
}

/// Tokenizes a single line (without trailing `\n`) into non-overlapping byte
/// ranges. Compatibility wrapper preserving the boolean block-comment API.
#[allow(dead_code)]
pub(crate) fn tokenize_line(
    line: &str,
    lang: Language,
    in_block_comment: &mut bool,
) -> Vec<TokenSpan> {
    let mut state = LineLexState {
        block_depth: u8::from(*in_block_comment),
        multiline_string: None,
        fence: if *in_block_comment && lang == Language::Markdown {
            Some(('`', 3, None))
        } else {
            None
        },
    };
    let tokens = tokenize_line_stateful(line, lang, &mut state);
    *in_block_comment = state.block_depth > 0 || state.fence.is_some();
    tokens
}

/// Tokenizes a single line (without trailing `\n`) with full cross-line state
/// (nested block comments, Python triple-quoted strings, JS template literals,
/// Rust raw strings, and language-tagged Markdown code fences).
pub(crate) fn tokenize_line_stateful(
    line: &str,
    lang: Language,
    state: &mut LineLexState,
) -> Vec<TokenSpan> {
    if line.is_empty() || matches!(lang, Language::Plain) {
        return Vec::new();
    }
    if matches!(lang, Language::Diff) {
        let kind = if line.starts_with("+++")
            || line.starts_with("---")
            || line.starts_with("diff ")
            || line.starts_with("index ")
        {
            Some(TokenKind::Meta)
        } else if line.starts_with("@@") {
            Some(TokenKind::Type)
        } else if line.starts_with('+') {
            Some(TokenKind::String)
        } else if line.starts_with('-') {
            Some(TokenKind::Deleted)
        } else {
            None
        };
        return kind
            .map(|kind| {
                vec![TokenSpan {
                    range: 0..line.len(),
                    kind,
                }]
            })
            .unwrap_or_default();
    }
    if matches!(lang, Language::Markdown) {
        let trimmed = line.trim_start();
        if let Some((fence_ch, fence_len, fence_lang)) = state.fence {
            if is_closing_fence_line(trimmed, fence_ch, usize::from(fence_len)) {
                state.fence = None;
                return vec![TokenSpan {
                    range: 0..line.len(),
                    kind: TokenKind::Meta,
                }];
            }
            if let Some(inner) =
                fence_lang.filter(|l| !matches!(l, Language::Markdown | Language::Plain))
            {
                let mut inner_state = LineLexState::default();
                return tokenize_line_stateful(line, inner, &mut inner_state);
            }
            return vec![TokenSpan {
                range: 0..line.len(),
                kind: TokenKind::String,
            }];
        }
        if let Some((ch, count, info)) = parse_opening_fence(trimmed) {
            state.fence = Some((ch, count.min(255) as u8, Language::from_fence_tag(info)));
            return vec![TokenSpan {
                range: 0..line.len(),
                kind: TokenKind::Meta,
            }];
        }
        if trimmed.starts_with('#')
            && trimmed.bytes().take_while(|b| *b == b'#').count() <= 6
            && trimmed.trim_start_matches('#').starts_with([' ', '\t'])
        {
            return vec![TokenSpan {
                range: 0..line.len(),
                kind: TokenKind::Keyword,
            }];
        }
        if trimmed.starts_with('>') {
            return vec![TokenSpan {
                range: 0..line.len(),
                kind: TokenKind::Comment,
            }];
        }
        if is_horizontal_rule(trimmed) {
            return vec![TokenSpan {
                range: 0..line.len(),
                kind: TokenKind::Meta,
            }];
        }
        let lead = line.len() - trimmed.len();
        if lead <= 3 {
            if let Some(rest) = trimmed
                .strip_prefix("- ")
                .or_else(|| trimmed.strip_prefix("* "))
                .or_else(|| trimmed.strip_prefix("+ "))
            {
                let extra = if rest.starts_with("[x] ")
                    || rest.starts_with("[X] ")
                    || rest.starts_with("[ ] ")
                {
                    4
                } else {
                    0
                };
                return vec![TokenSpan {
                    range: 0..(lead + 2 + extra).min(line.len()),
                    kind: TokenKind::Number,
                }];
            }
            let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0
                && matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')'))
                && trimmed.as_bytes().get(digits + 1) == Some(&b' ')
            {
                return vec![TokenSpan {
                    range: 0..(lead + digits + 2),
                    kind: TokenKind::Number,
                }];
            }
        }
        return Vec::new();
    }
    if matches!(lang, Language::Markup) {
        return tokenize_markup_line(line, state);
    }

    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;

    // Resume an open multiline string from a previous line.
    if let Some(delim) = state.multiline_string {
        match delim {
            MultilineString::PythonDouble | MultilineString::PythonSingle => {
                let close = if delim == MultilineString::PythonDouble {
                    "\"\"\""
                } else {
                    "'''"
                };
                let mut end = 0;
                let mut found = false;
                while end < n {
                    if bytes[end] == b'\\' {
                        end = (end + 2).min(n);
                        continue;
                    }
                    if line[end..].starts_with(close) {
                        end += 3;
                        found = true;
                        break;
                    }
                    end += 1;
                }
                out.push(TokenSpan {
                    range: 0..end,
                    kind: TokenKind::String,
                });
                if !found {
                    return out;
                }
                state.multiline_string = None;
                i = end;
            }
            MultilineString::Backtick => {
                let mut end = 0;
                let mut found = false;
                while end < n {
                    if bytes[end] == b'\\'
                        && matches!(lang, Language::JavaScript | Language::TypeScript)
                    {
                        end = (end + 2).min(n);
                        continue;
                    }
                    if bytes[end] == b'`' {
                        end += 1;
                        found = true;
                        break;
                    }
                    end += 1;
                }
                out.push(TokenSpan {
                    range: 0..end,
                    kind: TokenKind::String,
                });
                if !found {
                    return out;
                }
                state.multiline_string = None;
                i = end;
            }
            MultilineString::RustRaw(hashes) => {
                if let Some(end) = find_rust_raw_close(bytes, 0, usize::from(hashes)) {
                    out.push(TokenSpan {
                        range: 0..end,
                        kind: TokenKind::String,
                    });
                    state.multiline_string = None;
                    i = end;
                } else {
                    out.push(TokenSpan {
                        range: 0..n,
                        kind: TokenKind::String,
                    });
                    return out;
                }
            }
        }
    }

    // Resume an open block comment from a previous line.
    if state.block_depth > 0 {
        if let Some((b_start, b_end)) = lang.block_comment() {
            let end = advance_block_comment(
                line,
                i,
                b_start,
                b_end,
                lang.supports_nested_block_comment(),
                &mut state.block_depth,
            );
            if end > i {
                out.push(TokenSpan {
                    range: i..end,
                    kind: TokenKind::Comment,
                });
            }
            if state.block_depth > 0 {
                return out;
            }
            i = end;
        } else {
            state.block_depth = 0;
        }
    }

    let line_comment = lang.line_comment();
    let block_comment = lang.block_comment();

    while i < n {
        // Block comment (before line comment so Lua `--[[` beats `--`).
        if let Some((b_start, b_end)) = block_comment {
            if line[i..].starts_with(b_start) {
                state.block_depth = 1;
                let end = advance_block_comment(
                    line,
                    i + b_start.len(),
                    b_start,
                    b_end,
                    lang.supports_nested_block_comment(),
                    &mut state.block_depth,
                );
                out.push(TokenSpan {
                    range: i..end,
                    kind: TokenKind::Comment,
                });
                i = end;
                continue;
            }
        }

        // Line comment (TOML/INI also allow `;` comments).
        if line_comment.is_some_and(|prefix| line[i..].starts_with(prefix))
            || (matches!(lang, Language::Toml) && bytes[i] == b';')
        {
            out.push(TokenSpan {
                range: i..n,
                kind: TokenKind::Comment,
            });
            break;
        }

        let b = bytes[i];

        // JS/TS regex literal so `/https?:\/\//` does not start a `//` comment.
        if matches!(lang, Language::JavaScript | Language::TypeScript)
            && b == b'/'
            && bytes.get(i + 1) != Some(&b'/')
            && bytes.get(i + 1) != Some(&b'*')
            && can_start_js_regex(bytes, i)
        {
            let mut end = i + 1;
            let mut in_class = false;
            let mut closed = false;
            while end < n {
                if bytes[end] == b'\\' {
                    end = (end + 2).min(n);
                    continue;
                }
                if bytes[end] == b'[' {
                    in_class = true;
                } else if bytes[end] == b']' {
                    in_class = false;
                } else if bytes[end] == b'/' && !in_class {
                    end += 1;
                    closed = true;
                    break;
                }
                end += 1;
            }
            if closed {
                while end < n && bytes[end].is_ascii_alphabetic() {
                    end += 1;
                }
                out.push(TokenSpan {
                    range: i..end,
                    kind: TokenKind::String,
                });
                i = end;
                continue;
            }
        }

        // TOML / INI [section] headers
        if matches!(lang, Language::Toml) && b == b'[' && is_line_lead_indent(bytes, i) {
            if let Some(close) = bytes[i..].iter().position(|c| *c == b']') {
                let mut end = i + close + 1;
                if bytes.get(end) == Some(&b']') {
                    end += 1;
                }
                out.push(TokenSpan {
                    range: i..end,
                    kind: TokenKind::Meta,
                });
                i = end;
                continue;
            }
        }

        // Attributes / decorators / C preprocessor (indented supported)
        if (matches!(lang, Language::Rust)
            && b == b'#'
            && (bytes.get(i + 1) == Some(&b'[')
                || (bytes.get(i + 1) == Some(&b'!') && bytes.get(i + 2) == Some(&b'['))))
            || (matches!(
                lang,
                Language::Python | Language::Java | Language::Kotlin | Language::Swift
            ) && b == b'@'
                && is_line_lead_indent(bytes, i))
            || (matches!(lang, Language::C) && b == b'#' && is_line_lead_indent(bytes, i))
        {
            out.push(TokenSpan {
                range: i..n,
                kind: TokenKind::Meta,
            });
            break;
        }

        // Rust raw strings r"..." / r#"..."# / br#"..."#
        if matches!(lang, Language::Rust)
            && (b == b'r' || (b == b'b' && bytes.get(i + 1) == Some(&b'r')))
        {
            if let Some((after_open, hashes)) = parse_rust_raw_open(bytes, i) {
                if let Some(end) = find_rust_raw_close(bytes, after_open, hashes) {
                    out.push(TokenSpan {
                        range: i..end,
                        kind: TokenKind::String,
                    });
                    i = end;
                    continue;
                }
                out.push(TokenSpan {
                    range: i..n,
                    kind: TokenKind::String,
                });
                state.multiline_string = Some(MultilineString::RustRaw(hashes.min(255) as u8));
                return out;
            }
        }

        // Python triple-quoted strings ("""...""" / '''...''')
        if matches!(lang, Language::Python)
            && (line[i..].starts_with("\"\"\"") || line[i..].starts_with("'''"))
        {
            let delim = if b == b'"' {
                MultilineString::PythonDouble
            } else {
                MultilineString::PythonSingle
            };
            let close = if b == b'"' { "\"\"\"" } else { "'''" };
            let mut end = i + 3;
            let mut closed = false;
            while end < n {
                if bytes[end] == b'\\' {
                    end = (end + 2).min(n);
                    continue;
                }
                if line[end..].starts_with(close) {
                    end += 3;
                    closed = true;
                    break;
                }
                end += 1;
            }
            out.push(TokenSpan {
                range: i..end,
                kind: TokenKind::String,
            });
            if !closed {
                state.multiline_string = Some(delim);
                return out;
            }
            i = end;
            continue;
        }

        // Strings & Rust lifetimes
        if b == b'"'
            || b == b'\''
            || (matches!(
                lang,
                Language::JavaScript | Language::TypeScript | Language::Go | Language::Shell
            ) && b == b'`')
        {
            if matches!(lang, Language::Rust)
                && b == b'\''
                && bytes.get(i + 1).is_some_and(|c| is_ident_start(*c))
                && bytes.get(i + 2) != Some(&b'\'')
            {
                let mut end = i + 2;
                while end < n && is_ident_part(bytes[end]) {
                    end += 1;
                }
                out.push(TokenSpan {
                    range: i..end,
                    kind: TokenKind::Type,
                });
                i = end;
                continue;
            }
            let quote = b;
            let mut end = i + 1;
            let mut closed = false;
            while end < n {
                if bytes[end] == b'\\'
                    && (quote != b'`'
                        || matches!(lang, Language::JavaScript | Language::TypeScript))
                {
                    end = (end + 2).min(n);
                    continue;
                }
                if bytes[end] == quote {
                    end += 1;
                    closed = true;
                    break;
                }
                end += 1;
            }
            let kind = if matches!(lang, Language::Json) && quote == b'"' {
                let mut k = end;
                while k < n && matches!(bytes[k], b' ' | b'\t') {
                    k += 1;
                }
                if bytes.get(k) == Some(&b':') {
                    TokenKind::Meta
                } else {
                    TokenKind::String
                }
            } else {
                TokenKind::String
            };
            out.push(TokenSpan {
                range: i..end,
                kind,
            });
            if quote == b'`'
                && !closed
                && matches!(
                    lang,
                    Language::JavaScript | Language::TypeScript | Language::Go
                )
            {
                state.multiline_string = Some(MultilineString::Backtick);
                return out;
            }
            i = end;
            continue;
        }

        // CSS custom properties (`--var-name`)
        if matches!(lang, Language::Css)
            && b == b'-'
            && bytes.get(i + 1) == Some(&b'-')
            && bytes.get(i + 2).is_some_and(|c| is_ident_part(*c))
        {
            let mut end = i + 2;
            while end < n && (is_ident_part(bytes[end]) || bytes[end] == b'-') {
                end += 1;
            }
            out.push(TokenSpan {
                range: i..end,
                kind: TokenKind::Meta,
            });
            i = end;
            continue;
        }

        // Numbers
        if b.is_ascii_digit() && (i == 0 || !is_ident_part(bytes[i - 1])) {
            let mut end = i + 1;
            while end < n {
                let c = bytes[end];
                let exponent_sign =
                    matches!(c, b'+' | b'-') && matches!(bytes[end - 1], b'e' | b'E');
                if c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_') || exponent_sign {
                    end += 1;
                } else {
                    break;
                }
            }
            out.push(TokenSpan {
                range: i..end,
                kind: TokenKind::Number,
            });
            i = end;
            continue;
        }

        // Identifiers / keywords / keys
        if is_ident_start(b) {
            let mut end = i + 1;
            while end < n
                && (is_ident_part(bytes[end])
                    || (matches!(lang, Language::Css | Language::Yaml | Language::Toml)
                        && bytes[end] == b'-'))
            {
                end += 1;
            }
            let word = &line[i..end];
            let kind = match lang {
                Language::Json => {
                    matches!(word, "true" | "false" | "null").then_some(TokenKind::Number)
                }
                Language::Yaml | Language::Toml => {
                    let mut k = end;
                    while k < n && matches!(bytes[k], b' ' | b'\t') {
                        k += 1;
                    }
                    if bytes.get(k) == Some(&b':')
                        || (matches!(lang, Language::Toml) && bytes.get(k) == Some(&b'='))
                    {
                        Some(TokenKind::Meta)
                    } else if matches!(word, "true" | "false" | "null" | "none") {
                        Some(TokenKind::Number)
                    } else {
                        None
                    }
                }
                Language::Css => {
                    let mut k = end;
                    while k < n && matches!(bytes[k], b' ' | b'\t') {
                        k += 1;
                    }
                    (bytes.get(k) == Some(&b':')).then_some(TokenKind::Type)
                }
                _ => {
                    if is_keyword(lang, word) {
                        Some(TokenKind::Keyword)
                    } else if matches!(lang, Language::Rust) && bytes.get(end) == Some(&b'!') {
                        end += 1;
                        Some(TokenKind::Meta)
                    } else if word.as_bytes()[0].is_ascii_uppercase()
                        && word.bytes().any(|c| c.is_ascii_lowercase())
                    {
                        Some(TokenKind::Type)
                    } else {
                        None
                    }
                }
            };
            if let Some(kind) = kind {
                out.push(TokenSpan {
                    range: i..end,
                    kind,
                });
            }
            i = end;
            continue;
        }

        // Advance safely over multi-byte UTF-8 characters.
        if let Some(ch) = line[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn advance_block_comment(
    line: &str,
    mut pos: usize,
    b_start: &str,
    b_end: &str,
    nested: bool,
    depth: &mut u8,
) -> usize {
    let n = line.len();
    while pos < n && *depth > 0 {
        if nested && line[pos..].starts_with(b_start) {
            *depth = depth.saturating_add(1);
            pos += b_start.len();
        } else if line[pos..].starts_with(b_end) {
            *depth = depth.saturating_sub(1);
            pos += b_end.len();
        } else if let Some(ch) = line[pos..].chars().next() {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    pos
}

fn parse_rust_raw_open(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut k = i;
    if bytes.get(k) == Some(&b'b') {
        k += 1;
    }
    if bytes.get(k) != Some(&b'r') {
        return None;
    }
    k += 1;
    let mut hashes = 0usize;
    while bytes.get(k) == Some(&b'#') {
        hashes += 1;
        k += 1;
    }
    if bytes.get(k) != Some(&b'"') {
        return None;
    }
    Some((k + 1, hashes))
}

fn find_rust_raw_close(bytes: &[u8], start: usize, hashes: usize) -> Option<usize> {
    let n = bytes.len();
    let mut k = start;
    while k < n {
        if bytes[k] == b'"' {
            let mut h = 0;
            while h < hashes && k + 1 + h < n && bytes[k + 1 + h] == b'#' {
                h += 1;
            }
            if h == hashes {
                return Some(k + 1 + hashes);
            }
        }
        k += 1;
    }
    None
}

fn tokenize_markup_line(line: &str, state: &mut LineLexState) -> Vec<TokenSpan> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    if state.block_depth > 0 {
        if let Some(pos) = line.find("-->") {
            let end = pos + 3;
            out.push(TokenSpan {
                range: 0..end,
                kind: TokenKind::Comment,
            });
            state.block_depth = 0;
            i = end;
        } else {
            out.push(TokenSpan {
                range: 0..n,
                kind: TokenKind::Comment,
            });
            return out;
        }
    }
    while i < n {
        if line[i..].starts_with("<!--") {
            if let Some(pos) = line[i + 4..].find("-->") {
                let end = i + 4 + pos + 3;
                out.push(TokenSpan {
                    range: i..end,
                    kind: TokenKind::Comment,
                });
                i = end;
            } else {
                out.push(TokenSpan {
                    range: i..n,
                    kind: TokenKind::Comment,
                });
                state.block_depth = 1;
                break;
            }
            continue;
        }
        if bytes[i] == b'<'
            && bytes
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?'))
        {
            // Quote-aware scan for closing `>`.
            let mut close = None;
            let mut quote = None;
            let mut scan = i + 1;
            while scan < n {
                let c = bytes[scan];
                if let Some(q) = quote {
                    if c == q {
                        quote = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    quote = Some(c);
                } else if c == b'>' {
                    close = Some(scan);
                    break;
                }
                scan += 1;
            }
            let Some(end) = close else {
                break;
            };
            let mut j = i + 1;
            if j < end && matches!(bytes[j], b'/' | b'!' | b'?') {
                j += 1;
            }
            while j < end
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b':'))
            {
                j += 1;
            }
            out.push(TokenSpan {
                range: i..j,
                kind: TokenKind::Keyword,
            });
            while j <= end {
                let c = bytes[j];
                if c == b'"' || c == b'\'' {
                    let q = c;
                    let mut k = j + 1;
                    while k <= end && bytes[k] != q {
                        k += 1;
                    }
                    let stop = (k + 1).min(end + 1);
                    out.push(TokenSpan {
                        range: j..stop,
                        kind: TokenKind::String,
                    });
                    j = stop;
                } else if is_ident_start(c) {
                    let mut k = j + 1;
                    while k <= end
                        && (is_ident_part(bytes[k]) || bytes[k] == b'-' || bytes[k] == b':')
                    {
                        k += 1;
                    }
                    out.push(TokenSpan {
                        range: j..k,
                        kind: TokenKind::Type,
                    });
                    j = k;
                } else if c == b'>' || c == b'/' {
                    out.push(TokenSpan {
                        range: j..j + 1,
                        kind: TokenKind::Keyword,
                    });
                    j += 1;
                } else {
                    j += 1;
                }
            }
            i = end + 1;
            continue;
        }
        if let Some(ch) = line[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Strictly inert inline Markdown span (never links, images, or HTML).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum MdInline {
    Plain(String),
    Bold(String),
    Italic(String),
    Code(String),
    Strike(String),
}

/// Parses inline `**bold**`, `*italic*`, `` `code` ``, and `~~strike~~` into
/// strictly inert spans without interpreting HTML, URLs, or images.
#[allow(dead_code)]
pub(crate) fn parse_markdown_inlines(text: &str) -> Vec<MdInline> {
    let mut out: Vec<MdInline> = Vec::new();
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut plain_start = 0;

    let flush_plain = |out: &mut Vec<MdInline>, start: usize, end: usize| {
        if start < end {
            let chunk = &text[start..end];
            if let Some(MdInline::Plain(prev)) = out.last_mut() {
                prev.push_str(chunk);
            } else {
                out.push(MdInline::Plain(chunk.to_owned()));
            }
        }
    };

    while i < n {
        if bytes[i] == b'`' {
            if let Some(rel) = text[i + 1..].find('`') {
                if rel > 0 && !text[i + 1..i + 1 + rel].contains('\n') {
                    flush_plain(&mut out, plain_start, i);
                    out.push(MdInline::Code(text[i + 1..i + 1 + rel].to_owned()));
                    i += rel + 2;
                    plain_start = i;
                    continue;
                }
            }
        } else if text[i..].starts_with("**") || text[i..].starts_with("__") {
            let delim = &text[i..i + 2];
            if let Some(rel) = text[i + 2..].find(delim) {
                let inner = &text[i + 2..i + 2 + rel];
                if !inner.is_empty() && !inner.contains('\n') {
                    flush_plain(&mut out, plain_start, i);
                    out.push(MdInline::Bold(inner.to_owned()));
                    i += rel + 4;
                    plain_start = i;
                    continue;
                }
            }
        } else if text[i..].starts_with("~~") {
            if let Some(rel) = text[i + 2..].find("~~") {
                let inner = &text[i + 2..i + 2 + rel];
                if !inner.is_empty() && !inner.contains('\n') {
                    flush_plain(&mut out, plain_start, i);
                    out.push(MdInline::Strike(inner.to_owned()));
                    i += rel + 4;
                    plain_start = i;
                    continue;
                }
            }
        } else if bytes[i] == b'*'
            && bytes.get(i + 1) != Some(&b'*')
            && bytes.get(i + 1) != Some(&b' ')
        {
            if let Some(rel) = text[i + 1..].find('*') {
                let inner = &text[i + 1..i + 1 + rel];
                if !inner.is_empty() && !inner.contains('\n') && !inner.ends_with(' ') {
                    flush_plain(&mut out, plain_start, i);
                    out.push(MdInline::Italic(inner.to_owned()));
                    i += rel + 2;
                    plain_start = i;
                    continue;
                }
            }
        }
        if let Some(ch) = text[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    flush_plain(&mut out, plain_start, n);
    out
}

/// Strictly inert Markdown blocks for native reading views.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MdBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(String),
    Bullet(String),
    Task {
        checked: bool,
        text: String,
    },
    Ordered {
        marker: String,
        text: String,
    },
    Quote(String),
    Code {
        lang: String,
        code: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Rule,
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut marker = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if marker.is_none() {
                marker = Some(ch);
            } else if marker != Some(ch) {
                return false;
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize, &str)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|c| *c == first).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    Some((first, count, info))
}

fn is_closing_fence_line(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|c| *c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let lead = line.bytes().take_while(|b| *b == b' ').count();
    if lead > 3 {
        return None;
    }
    let rest = &line[lead..];
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after = &rest[hashes..];
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    let title = after.trim().trim_end_matches('#').trim();
    if title.is_empty() {
        return None;
    }
    Some((hashes as u8, title))
}

fn parse_bullet(line: &str) -> Option<&str> {
    let lead = line.bytes().take_while(|b| *b == b' ').count();
    if lead > 3 {
        return None;
    }
    let rest = &line[lead..];
    let first = rest.as_bytes().first().copied()?;
    if !matches!(first, b'-' | b'+' | b'*') {
        return None;
    }
    let after = &rest[1..];
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    Some(after.trim_start())
}

fn parse_ordered(line: &str) -> Option<(String, &str)> {
    let lead = line.bytes().take_while(|b| *b == b' ').count();
    if lead > 3 {
        return None;
    }
    let rest = &line[lead..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 6 {
        return None;
    }
    let sep = *rest.as_bytes().get(digits)?;
    if !matches!(sep, b'.' | b')') {
        return None;
    }
    let after = &rest[digits + 1..];
    if !after.starts_with([' ', '\t']) {
        return None;
    }
    Some((rest[..=digits].to_owned(), after.trim_start()))
}

fn is_table_divider(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return false;
    }
    let body = trimmed.trim_start_matches('|').trim_end_matches('|');
    let mut cells = 0usize;
    for part in body.split('|') {
        let cell = part.trim();
        let core = cell.trim_start_matches(':').trim_end_matches(':');
        if core.len() < 3 || !core.bytes().all(|b| b == b'-') {
            return false;
        }
        cells += 1;
    }
    cells >= 1
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim().trim_start_matches('|').trim_end_matches('|');
    trimmed.split('|').map(|c| c.trim().to_owned()).collect()
}

fn is_table_start(lines: &[&str], index: usize) -> bool {
    index + 1 < lines.len() && lines[index].contains('|') && is_table_divider(lines[index + 1])
}

/// Parses bounded, strictly inert Markdown blocks (no HTML, images, or active links).
pub(crate) fn parse_markdown_blocks(source: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() && blocks.len() < MAX_MARKDOWN_BLOCKS {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if let Some((fence_ch, fence_len, info)) = parse_opening_fence(trimmed) {
            let start = i + 1;
            i += 1;
            while i < lines.len() {
                if is_closing_fence_line(lines[i].trim(), fence_ch, fence_len) {
                    break;
                }
                i += 1;
            }
            let code = lines[start..i].join("\n");
            let lang = info
                .split_whitespace()
                .next()
                .unwrap_or("")
                .chars()
                .take(24)
                .collect();
            blocks.push(MdBlock::Code { lang, code });
            if i < lines.len() {
                i += 1;
            }
            continue;
        }
        if let Some((level, title)) = parse_heading(line) {
            blocks.push(MdBlock::Heading {
                level,
                text: title.to_owned(),
            });
            i += 1;
            continue;
        }
        if is_horizontal_rule(trimmed) {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }
        if is_table_start(&lines, i) {
            let headers = split_table_row(lines[i]);
            let cols = headers.len();
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len()
                && rows.len() < 128
                && !lines[i].trim().is_empty()
                && lines[i].contains('|')
            {
                let mut cells = split_table_row(lines[i]);
                cells.resize(cols, String::new());
                rows.push(cells);
                i += 1;
            }
            blocks.push(MdBlock::Table { headers, rows });
            continue;
        }
        if trimmed.starts_with('>') {
            let mut quoted = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    quoted.push(rest.strip_prefix(' ').unwrap_or(rest));
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MdBlock::Quote(quoted.join("\n")));
            continue;
        }
        if let Some(item) = parse_bullet(line) {
            if let Some(rest) = item
                .strip_prefix("[x] ")
                .or_else(|| item.strip_prefix("[X] "))
            {
                blocks.push(MdBlock::Task {
                    checked: true,
                    text: rest.to_owned(),
                });
            } else if let Some(rest) = item.strip_prefix("[ ] ") {
                blocks.push(MdBlock::Task {
                    checked: false,
                    text: rest.to_owned(),
                });
            } else {
                blocks.push(MdBlock::Bullet(item.to_owned()));
            }
            i += 1;
            continue;
        }
        if let Some((marker, item)) = parse_ordered(line) {
            blocks.push(MdBlock::Ordered {
                marker,
                text: item.to_owned(),
            });
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < lines.len() {
            let next = lines[i];
            let nt = next.trim();
            if nt.is_empty()
                || parse_opening_fence(nt).is_some()
                || parse_heading(next).is_some()
                || is_horizontal_rule(nt)
                || is_table_start(&lines, i)
                || nt.starts_with('>')
                || parse_bullet(next).is_some()
                || parse_ordered(next).is_some()
            {
                break;
            }
            i += 1;
        }
        blocks.push(MdBlock::Paragraph(lines[start..i].join("\n")));
    }
    if i < lines.len() {
        blocks.push(MdBlock::Code {
            lang: String::new(),
            code: lines[i..].join("\n"),
        });
    }
    blocks
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct OutlineItem {
    pub line: usize,
    pub level: u8,
    pub label: String,
}

fn take_ident(s: &str) -> &str {
    let end = s
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-' | b':'))
        .count();
    &s[..end]
}

/// Extracts document headings (Markdown) or top-level symbols/sections (code/config)
/// with 1-based line numbers, capped at `MAX_OUTLINE_ITEMS`.
#[allow(dead_code)]
pub(crate) fn extract_outline(source: &str, lang: Language) -> Vec<OutlineItem> {
    let mut items = Vec::new();
    if matches!(lang, Language::Markdown) {
        let mut fence: Option<(char, usize)> = None;
        for (idx, line) in source.split('\n').enumerate() {
            if items.len() >= MAX_OUTLINE_ITEMS {
                break;
            }
            let trimmed = line.trim();
            if let Some((ch, len)) = fence {
                if is_closing_fence_line(trimmed, ch, len) {
                    fence = None;
                }
                continue;
            }
            if let Some((ch, len, _)) = parse_opening_fence(trimmed) {
                fence = Some((ch, len));
                continue;
            }
            if let Some((level, title)) = parse_heading(line) {
                items.push(OutlineItem {
                    line: idx + 1,
                    level,
                    label: title.chars().take(80).collect(),
                });
            }
        }
        return items;
    }

    for (idx, line) in source.split('\n').enumerate() {
        if items.len() >= MAX_OUTLINE_ITEMS {
            break;
        }
        if line.len() > 320 {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        if indent > 4 {
            continue;
        }
        let level = if indent > 0 { 2 } else { 1 };
        let trimmed = &line[indent..];
        match lang {
            Language::Rust => {
                let mut rest = trimmed;
                if let Some(after) = rest.strip_prefix("pub") {
                    if let Some(after_paren) = after.strip_prefix('(') {
                        if let Some(close) = after_paren.find(')') {
                            rest = after_paren[close + 1..].trim_start();
                        }
                    } else if after.starts_with(' ') {
                        rest = after.trim_start();
                    }
                }
                for prefix in ["async ", "unsafe ", "const ", "extern \"C\" "] {
                    if let Some(after) = rest.strip_prefix(prefix) {
                        rest = after.trim_start();
                    }
                }
                for kw in [
                    "fn ", "struct ", "enum ", "trait ", "impl ", "mod ", "type ",
                ] {
                    if let Some(after) = rest.strip_prefix(kw) {
                        let name = take_ident(after.trim_start_matches('<'));
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level,
                                label: format!("{}{name}", kw),
                            });
                        }
                        break;
                    }
                }
            }
            Language::JavaScript | Language::TypeScript => {
                let mut rest = trimmed;
                for prefix in ["export ", "default ", "async ", "declare ", "abstract "] {
                    if let Some(after) = rest.strip_prefix(prefix) {
                        rest = after.trim_start();
                    }
                }
                for kw in ["function ", "class ", "interface ", "type ", "enum "] {
                    if let Some(after) = rest.strip_prefix(kw) {
                        let name = take_ident(after);
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level,
                                label: format!("{kw}{name}"),
                            });
                        }
                        break;
                    }
                }
            }
            Language::Python => {
                let rest = trimmed.strip_prefix("async ").unwrap_or(trimmed);
                for kw in ["def ", "class "] {
                    if let Some(after) = rest.strip_prefix(kw) {
                        let name = take_ident(after);
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level,
                                label: format!("{kw}{name}"),
                            });
                        }
                        break;
                    }
                }
            }
            Language::Go => {
                if indent == 0 {
                    if let Some(after) = trimmed.strip_prefix("func ") {
                        let after = if let Some(recv) = after.strip_prefix('(') {
                            recv.split_once(')').map_or("", |(_, r)| r.trim_start())
                        } else {
                            after
                        };
                        let name = take_ident(after);
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level: 1,
                                label: format!("func {name}"),
                            });
                        }
                    } else if let Some(after) = trimmed.strip_prefix("type ") {
                        let name = take_ident(after);
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level: 1,
                                label: format!("type {name}"),
                            });
                        }
                    }
                }
            }
            Language::Java
            | Language::Kotlin
            | Language::Swift
            | Language::Ruby
            | Language::Zig
            | Language::C => {
                let mut rest = trimmed;
                for prefix in [
                    "pub ",
                    "public ",
                    "private ",
                    "protected ",
                    "internal ",
                    "static ",
                    "final ",
                    "open ",
                    "data ",
                    "sealed ",
                    "async ",
                ] {
                    if let Some(after) = rest.strip_prefix(prefix) {
                        rest = after.trim_start();
                    }
                }
                for kw in [
                    "class ",
                    "struct ",
                    "enum ",
                    "interface ",
                    "protocol ",
                    "record ",
                    "module ",
                    "def ",
                    "fun ",
                    "func ",
                    "fn ",
                ] {
                    if let Some(after) = rest.strip_prefix(kw) {
                        let name = take_ident(after);
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level,
                                label: format!("{kw}{name}"),
                            });
                        }
                        break;
                    }
                }
            }
            Language::Toml => {
                let t = trimmed.trim_end();
                if t.starts_with('[') && t.ends_with(']') && t.len() > 2 {
                    items.push(OutlineItem {
                        line: idx + 1,
                        level: if t.starts_with("[[") { 2 } else { 1 },
                        label: t.chars().take(80).collect(),
                    });
                }
            }
            Language::Yaml => {
                if indent == 0 {
                    if let Some((key, _)) = trimmed.split_once(':') {
                        if !key.is_empty()
                            && !key.starts_with('#')
                            && !key.starts_with('-')
                            && key.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
                            })
                        {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level: 1,
                                label: key.to_owned(),
                            });
                        }
                    }
                }
            }
            Language::Proto => {
                for kw in ["message ", "enum ", "service ", "rpc "] {
                    if let Some(after) = trimmed.strip_prefix(kw) {
                        let name = take_ident(after);
                        if !name.is_empty() {
                            items.push(OutlineItem {
                                line: idx + 1,
                                level: if kw == "rpc " { 2 } else { 1 },
                                label: format!("{kw}{name}"),
                            });
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_languages_and_formats_sizes() {
        assert_eq!(Language::detect(Path::new("src/main.rs")), Language::Rust);
        assert_eq!(
            Language::detect(Path::new("src/main.rs:42:3")),
            Language::Rust
        );
        assert_eq!(
            Language::detect(Path::new("README.md:12:3")),
            Language::Markdown
        );
        assert_eq!(Language::detect(Path::new("App.tsx")), Language::TypeScript);
        assert_eq!(Language::detect(Path::new("Main.java")), Language::Java);
        assert_eq!(Language::detect(Path::new("lib.kt")), Language::Kotlin);
        assert_eq!(Language::detect(Path::new("Dockerfile")), Language::Shell);
        assert_eq!(
            Language::detect(Path::new("Dockerfile")).label(Path::new("Dockerfile")),
            "Dockerfile"
        );
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(2048), "2.0 KiB");
    }

    #[test]
    fn tokenizes_rust_and_tracks_block_comments() {
        let mut in_block = false;
        let line1 = "pub fn add(x: usize) -> usize { /* start";
        let spans1 = tokenize_line(line1, Language::Rust, &mut in_block);
        assert!(in_block);
        assert!(spans1.iter().any(|t| t.kind == TokenKind::Keyword));
        assert!(spans1.iter().any(|t| t.kind == TokenKind::Comment));

        let line2 = "still comment */ let n = 42;";
        let spans2 = tokenize_line(line2, Language::Rust, &mut in_block);
        assert!(!in_block);
        assert!(spans2.iter().any(|t| t.kind == TokenKind::Number));
    }

    #[test]
    fn rust_preview_distinguishes_lifetimes_chars_and_exponent_signs() {
        let line = "'pane 'a' 1.5e-3+2E+4-7_000";
        let mut in_comment = false;
        let spans = tokenize_line(line, Language::Rust, &mut in_comment);
        let tokens: Vec<_> = spans
            .iter()
            .map(|span| (&line[span.range.clone()], span.kind))
            .collect();
        assert_eq!(
            tokens,
            [
                ("'pane", TokenKind::Type),
                ("'a'", TokenKind::String),
                ("1.5e-3", TokenKind::Number),
                ("2E+4", TokenKind::Number),
                ("7_000", TokenKind::Number),
            ]
        );
    }

    #[test]
    fn precomputed_states_handle_multiline_constructs_and_fences() {
        let src = "/* outer\n/* nested */\nstill comment */\nlet x = r#\"raw\nline\"#;\n";
        let lines: Vec<&str> = src.split('\n').collect();
        let states = precompute_line_states(lines.iter().copied(), Language::Rust);
        assert_eq!(states.len(), lines.len());
        let mut st = states[2];
        let spans = tokenize_line_stateful(lines[2], Language::Rust, &mut st);
        assert_eq!(spans[0].kind, TokenKind::Comment);
        let mut st4 = states[4];
        let spans4 = tokenize_line_stateful(lines[4], Language::Rust, &mut st4);
        assert_eq!(spans4[0].kind, TokenKind::String);

        let md = "```rust\npub fn hi() {}\n```\n";
        let md_lines: Vec<&str> = md.split('\n').collect();
        let md_states = precompute_line_states(md_lines.iter().copied(), Language::Markdown);
        let mut mst = md_states[1];
        let md_spans = tokenize_line_stateful(md_lines[1], Language::Markdown, &mut mst);
        assert!(md_spans.iter().any(|s| s.kind == TokenKind::Keyword));
    }

    #[test]
    fn parses_bounded_inert_markdown_blocks_and_inlines() {
        let md = "# Title\n\nHello **world** `code` *em* ~~old~~\n\n- [x] done\n- [ ] todo\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n";
        let blocks = parse_markdown_blocks(md);
        assert!(matches!(blocks[0], MdBlock::Heading { level: 1, .. }));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, MdBlock::Task { checked: true, .. })));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, MdBlock::Table { headers, rows } if headers.len() == 2 && rows.len() == 1)));
        assert!(blocks
            .iter()
            .any(|b| matches!(b, MdBlock::Code { lang, .. } if lang == "rust")));

        let inlines = parse_markdown_inlines("a **b** `c` *d* ~~e~~");
        assert!(inlines.contains(&MdInline::Bold("b".into())));
        assert!(inlines.contains(&MdInline::Code("c".into())));
        assert!(inlines.contains(&MdInline::Italic("d".into())));
        assert!(inlines.contains(&MdInline::Strike("e".into())));
    }

    #[test]
    fn extracts_outline_for_markdown_and_rust() {
        let md = "# One\n```sh\n# ignored\n```\n## Two\n";
        let md_items = extract_outline(md, Language::Markdown);
        assert_eq!(md_items.len(), 2);
        assert_eq!(md_items[0].line, 1);
        assert_eq!(md_items[1].line, 5);

        let rs = "pub struct Foo {}\npub async fn bar() {}\n";
        let rs_items = extract_outline(rs, Language::Rust);
        assert_eq!(rs_items.len(), 2);
        assert_eq!(rs_items[0].label, "struct Foo");
        assert_eq!(rs_items[1].label, "fn bar");
    }
}
