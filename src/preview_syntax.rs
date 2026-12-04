//! Inert, zero-dependency syntax tokenizer and bounded Markdown block parser
//! for read-only file previews.

use std::ops::Range;
use std::path::Path;

pub(crate) const MAX_MARKDOWN_BLOCKS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Plain,
    Rust,
    JavaScript,
    TypeScript,
    Python,
    Go,
    C,
    Shell,
    Json,
    Toml,
    Yaml,
    Css,
    Markup,
    Markdown,
    Sql,
    Diff,
}

impl Language {
    pub fn detect(path: &Path) -> Self {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        if lower == "dockerfile" || lower.starts_with("dockerfile.") {
            return Self::Shell;
        }
        if lower == "makefile" || lower == "gnumakefile" {
            return Self::Shell;
        }
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Self::Rust,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "py" | "pyi" => Self::Python,
            "go" => Self::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => Self::C,
            "sh" | "bash" | "zsh" | "fish" | "nix" => Self::Shell,
            "json" | "jsonc" => Self::Json,
            "toml" => Self::Toml,
            "yml" | "yaml" => Self::Yaml,
            "css" | "scss" | "less" => Self::Css,
            "html" | "htm" | "xml" | "svg" => Self::Markup,
            "md" | "markdown" => Self::Markdown,
            "sql" => Self::Sql,
            "diff" | "patch" => Self::Diff,
            _ => Self::Plain,
        }
    }

    pub fn label(self, path: &Path) -> &'static str {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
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
            (Self::Shell, "nix") => "Nix",
            (Self::Shell, _) => {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if name.eq_ignore_ascii_case("dockerfile") {
                    "Dockerfile"
                } else if name.eq_ignore_ascii_case("makefile") {
                    "Makefile"
                } else {
                    "Shell"
                }
            }
            (Self::Json, _) => "JSON",
            (Self::Toml, _) => "TOML",
            (Self::Yaml, _) => "YAML",
            (Self::Css, "scss") => "SCSS",
            (Self::Css, _) => "CSS",
            (Self::Markup, "svg") => "SVG",
            (Self::Markup, "xml") => "XML",
            (Self::Markup, _) => "HTML",
            (Self::Markdown, _) => "Markdown",
            (Self::Sql, _) => "SQL",
            (Self::Diff, _) => "Diff",
            (Self::Plain, _) => "Text",
        }
    }

    pub fn is_markdown(self) -> bool {
        matches!(self, Self::Markdown)
    }

    fn line_comment(self) -> Option<&'static str> {
        match self {
            Self::Rust | Self::JavaScript | Self::TypeScript | Self::Go | Self::C => Some("//"),
            Self::Python | Self::Shell | Self::Toml | Self::Yaml => Some("#"),
            Self::Sql => Some("--"),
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
            | Self::Css
            | Self::Sql => Some(("/*", "*/")),
            Self::Markup => Some(("<!--", "-->")),
            _ => None,
        }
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
    pub const ALL: [Self; 7] = [
        Self::Keyword,
        Self::Type,
        Self::String,
        Self::Number,
        Self::Comment,
        Self::Meta,
        Self::Deleted,
    ];

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Self::Keyword => [122, 162, 247], // soft indigo-blue
            Self::Type => [125, 207, 255],    // ice cyan
            Self::String => [158, 206, 106],  // sage green
            Self::Number => [255, 158, 100],  // warm peach
            Self::Comment => [115, 134, 158], // muted slate
            Self::Meta => [187, 154, 247],    // soft lavender
            Self::Deleted => [247, 118, 142], // coral rose
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Token {
    pub range: Range<usize>,
    pub kind: TokenKind,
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
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "return"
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
                | "match"
                | "case"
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
                | "nullptr"
                | "operator"
                | "private"
                | "protected"
                | "public"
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
            )
        }
        _ => false,
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_part(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

pub(crate) fn tokenize_line(line: &str, lang: Language, in_block_comment: &mut bool) -> Vec<Token> {
    let mut out = Vec::new();
    if line.is_empty() || matches!(lang, Language::Plain) {
        return out;
    }
    if matches!(lang, Language::Diff) {
        let kind = if line.starts_with("+++") || line.starts_with("---") {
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
        if let Some(kind) = kind {
            out.push(Token {
                range: 0..line.len(),
                kind,
            });
        }
        return out;
    }
    if matches!(lang, Language::Markdown) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            *in_block_comment = !*in_block_comment;
            out.push(Token {
                range: 0..line.len(),
                kind: TokenKind::Meta,
            });
            return out;
        }
        if *in_block_comment {
            out.push(Token {
                range: 0..line.len(),
                kind: TokenKind::String,
            });
            return out;
        }
        if trimmed.starts_with('#') {
            out.push(Token {
                range: 0..line.len(),
                kind: TokenKind::Keyword,
            });
            return out;
        }
        if trimmed.starts_with('>') {
            out.push(Token {
                range: 0..line.len(),
                kind: TokenKind::Comment,
            });
            return out;
        }
        if let Some(prefix_len) = markdown_list_prefix(line) {
            out.push(Token {
                range: 0..prefix_len,
                kind: TokenKind::Number,
            });
        }
        return out;
    }

    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    if *in_block_comment {
        if let Some((_, close)) = lang.block_comment() {
            if let Some(pos) = line.find(close) {
                let end = pos + close.len();
                out.push(Token {
                    range: 0..end,
                    kind: TokenKind::Comment,
                });
                *in_block_comment = false;
                i = end;
            } else {
                out.push(Token {
                    range: 0..n,
                    kind: TokenKind::Comment,
                });
                return out;
            }
        } else {
            *in_block_comment = false;
        }
    }

    if matches!(lang, Language::Markup) {
        tokenize_markup_line(line, i, in_block_comment, &mut out);
        return out;
    }

    let line_comment = lang.line_comment();
    let block_comment = lang.block_comment();

    // Whole-line TOML section header or C preprocessor / Rust attribute / Python decorator
    let trimmed = line[i..].trim_start();
    let lead = n - trimmed.len();
    if matches!(lang, Language::Toml) && trimmed.starts_with('[') && trimmed.contains(']') {
        if let Some(close) = line[lead..].find(']') {
            out.push(Token {
                range: lead..lead + close + 1,
                kind: TokenKind::Meta,
            });
            return out;
        }
    }
    if (matches!(lang, Language::Rust) && (trimmed.starts_with("#[") || trimmed.starts_with("#![")))
        || (matches!(lang, Language::Python) && trimmed.starts_with('@'))
        || (matches!(lang, Language::C) && trimmed.starts_with('#'))
    {
        out.push(Token {
            range: lead..n,
            kind: TokenKind::Meta,
        });
        return out;
    }

    while i < n {
        let rest = &line[i..];
        if let Some(lc) = line_comment {
            if rest.starts_with(lc) {
                out.push(Token {
                    range: i..n,
                    kind: TokenKind::Comment,
                });
                break;
            }
        }
        if let Some((open, close)) = block_comment {
            if let Some(after_open) = rest.strip_prefix(open) {
                if let Some(pos) = after_open.find(close) {
                    let end = i + open.len() + pos + close.len();
                    out.push(Token {
                        range: i..end,
                        kind: TokenKind::Comment,
                    });
                    i = end;
                    continue;
                } else {
                    *in_block_comment = true;
                    out.push(Token {
                        range: i..n,
                        kind: TokenKind::Comment,
                    });
                    break;
                }
            }
        }

        let b = bytes[i];
        // Strings & Rust lifetimes
        if b == b'"'
            || b == b'\''
            || (matches!(lang, Language::JavaScript | Language::TypeScript) && b == b'`')
        {
            if matches!(lang, Language::Rust)
                && b == b'\''
                && i + 1 < n
                && is_ident_start(bytes[i + 1])
                && bytes.get(i + 2).copied() != Some(b'\'')
            {
                let mut end = i + 2;
                while end < n && is_ident_part(bytes[end]) {
                    end += 1;
                }
                out.push(Token {
                    range: i..end,
                    kind: TokenKind::Type,
                });
                i = end;
                continue;
            }
            let quote = b;
            let mut end = i + 1;
            while end < n {
                if bytes[end] == b'\\' {
                    end = (end + 2).min(n);
                    continue;
                }
                if bytes[end] == quote {
                    end += 1;
                    break;
                }
                end += 1;
            }
            // Ensure end stays on a UTF-8 char boundary
            while end < n && !line.is_char_boundary(end) {
                end += 1;
            }
            let kind = if matches!(lang, Language::Json) && quote == b'"' {
                let after = line[end..].trim_start();
                if after.starts_with(':') {
                    TokenKind::Meta
                } else {
                    TokenKind::String
                }
            } else {
                TokenKind::String
            };
            out.push(Token {
                range: i..end,
                kind,
            });
            i = end;
            continue;
        }

        // Numbers
        if b.is_ascii_digit() && (i == 0 || !is_ident_part(bytes[i - 1])) {
            let mut end = i + 1;
            while end < n
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'.' | b'_'))
            {
                end += 1;
            }
            out.push(Token {
                range: i..end,
                kind: TokenKind::Number,
            });
            i = end;
            continue;
        }

        // Identifiers / keywords / keys
        if is_ident_start(b) {
            let mut end = i + 1;
            let allow_dash = matches!(lang, Language::Css | Language::Yaml | Language::Toml);
            while end < n && (is_ident_part(bytes[end]) || (allow_dash && bytes[end] == b'-')) {
                end += 1;
            }
            let word = &line[i..end];
            let kind = if matches!(lang, Language::Json) {
                matches!(word, "true" | "false" | "null").then_some(TokenKind::Number)
            } else if matches!(lang, Language::Yaml | Language::Toml) {
                let after = line[end..].trim_start();
                if after.starts_with(':')
                    || (matches!(lang, Language::Toml) && after.starts_with('='))
                {
                    Some(TokenKind::Meta)
                } else if matches!(word, "true" | "false" | "null" | "none") {
                    Some(TokenKind::Number)
                } else {
                    None
                }
            } else if matches!(lang, Language::Css) {
                line[end..]
                    .trim_start()
                    .starts_with(':')
                    .then_some(TokenKind::Type)
            } else if is_keyword(lang, word) {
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
            };
            if let Some(kind) = kind {
                out.push(Token {
                    range: i..end,
                    kind,
                });
            }
            i = end;
            continue;
        }

        // Advance one UTF-8 char
        let step = line[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }

    out
}

fn tokenize_markup_line(
    line: &str,
    mut i: usize,
    in_block_comment: &mut bool,
    out: &mut Vec<Token>,
) {
    let bytes = line.as_bytes();
    let n = bytes.len();
    while i < n {
        if line[i..].starts_with("<!--") {
            if let Some(pos) = line[i + 4..].find("-->") {
                let end = i + 4 + pos + 3;
                out.push(Token {
                    range: i..end,
                    kind: TokenKind::Comment,
                });
                i = end;
            } else {
                *in_block_comment = true;
                out.push(Token {
                    range: i..n,
                    kind: TokenKind::Comment,
                });
                break;
            }
            continue;
        }
        if bytes[i] == b'<' {
            let tag_start = i;
            let mut end = i + 1;
            if end < n && bytes[end] == b'/' {
                end += 1;
            }
            while end < n
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'-' | b'_' | b':'))
            {
                end += 1;
            }
            if end > tag_start + 1 {
                out.push(Token {
                    range: tag_start..end,
                    kind: TokenKind::Keyword,
                });
            }
            i = end;
            while i < n && bytes[i] != b'>' {
                if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let quote = bytes[i];
                    let s = i;
                    i += 1;
                    while i < n && bytes[i] != quote {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    out.push(Token {
                        range: s..i,
                        kind: TokenKind::String,
                    });
                } else if is_ident_start(bytes[i]) {
                    let s = i;
                    while i < n && (is_ident_part(bytes[i]) || matches!(bytes[i], b'-' | b':')) {
                        i += 1;
                    }
                    out.push(Token {
                        range: s..i,
                        kind: TokenKind::Type,
                    });
                } else {
                    let step = line[i..].chars().next().map_or(1, char::len_utf8);
                    i += step;
                }
            }
            if i < n && bytes[i] == b'>' {
                out.push(Token {
                    range: i..i + 1,
                    kind: TokenKind::Keyword,
                });
                i += 1;
            }
            continue;
        }
        let step = line[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }
}

fn markdown_list_prefix(line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'-' | b'+' | b'*')
        && matches!(bytes[1], b' ' | b'\t')
    {
        return Some(indent + 2);
    }
    let mut digits = 0;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits + 1 < bytes.len()
        && matches!(bytes[digits], b'.' | b')')
        && matches!(bytes[digits + 1], b' ' | b'\t')
    {
        return Some(indent + digits + 2);
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MdBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    Bullet(String),
    Ordered { marker: String, text: String },
    Quote(String),
    Code { lang: String, code: String },
    Rule,
}

fn parse_md_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if rest.starts_with(' ') || rest.starts_with('\t') {
            return Some((hashes as u8, rest.trim()));
        }
    }
    None
}

fn parse_md_fence(line: &str) -> Option<(u8, usize, &str)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let ch = *trimmed.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|&b| b == ch).count();
    if count >= 3 {
        Some((ch, count, trimmed[count..].trim()))
    } else {
        None
    }
}

fn is_md_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let mut marker = None;
    let mut count = 0usize;
    for b in trimmed.bytes() {
        if matches!(b, b' ' | b'\t') {
            continue;
        }
        if !matches!(b, b'-' | b'*' | b'_') {
            return false;
        }
        match marker {
            None => marker = Some(b),
            Some(m) if m != b => return false,
            _ => {}
        }
        count += 1;
    }
    count >= 3
}

fn parse_md_bullet(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'-' | b'+' | b'*')
        && matches!(bytes[1], b' ' | b'\t')
    {
        Some(trimmed[2..].trim())
    } else {
        None
    }
}

fn parse_md_ordered(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut digits = 0;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    if digits > 0
        && digits + 1 < bytes.len()
        && matches!(bytes[digits], b'.' | b')')
        && matches!(bytes[digits + 1], b' ' | b'\t')
    {
        Some((&trimmed[..=digits], trimmed[digits + 2..].trim()))
    } else {
        None
    }
}

fn parse_md_quote(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    trimmed
        .strip_prefix('>')
        .map(|s| s.strip_prefix(' ').unwrap_or(s))
}

/// Parse Markdown into a strictly bounded list of inert blocks.
/// Never interprets HTML, link destinations, or image URIs.
pub(crate) fn parse_markdown_blocks(source: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = source.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() && blocks.len() < MAX_MARKDOWN_BLOCKS {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some((ch, count, lang)) = parse_md_fence(line) {
            i += 1;
            let start = i;
            while i < lines.len() {
                if let Some((end_ch, end_count, rest)) = parse_md_fence(lines[i]) {
                    if end_ch == ch && end_count >= count && rest.is_empty() {
                        break;
                    }
                }
                i += 1;
            }
            blocks.push(MdBlock::Code {
                lang: lang.to_string(),
                code: lines[start..i].join("\n"),
            });
            if i < lines.len() {
                i += 1;
            }
        } else if let Some((level, text)) = parse_md_heading(line) {
            blocks.push(MdBlock::Heading {
                level,
                text: text.to_string(),
            });
            i += 1;
        } else if is_md_rule(line) {
            blocks.push(MdBlock::Rule);
            i += 1;
        } else if parse_md_quote(line).is_some() {
            let mut quoted = Vec::new();
            while i < lines.len() {
                let Some(text) = parse_md_quote(lines[i]) else {
                    break;
                };
                quoted.push(text);
                i += 1;
            }
            blocks.push(MdBlock::Quote(quoted.join("\n")));
        } else if let Some(text) = parse_md_bullet(line) {
            blocks.push(MdBlock::Bullet(text.to_string()));
            i += 1;
        } else if let Some((marker, text)) = parse_md_ordered(line) {
            blocks.push(MdBlock::Ordered {
                marker: marker.to_string(),
                text: text.to_string(),
            });
            i += 1;
        } else {
            let start = i;
            i += 1;
            while i < lines.len()
                && !lines[i].trim().is_empty()
                && parse_md_heading(lines[i]).is_none()
                && parse_md_fence(lines[i]).is_none()
                && parse_md_bullet(lines[i]).is_none()
                && parse_md_ordered(lines[i]).is_none()
                && parse_md_quote(lines[i]).is_none()
                && !is_md_rule(lines[i])
            {
                i += 1;
            }
            blocks.push(MdBlock::Paragraph(lines[start..i].join("\n")));
        }
    }

    if i < lines.len() {
        blocks.push(MdBlock::Code {
            lang: String::new(),
            code: lines[i..].join("\n"),
        });
    }

    blocks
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_languages_and_formats_sizes() {
        assert_eq!(Language::detect(Path::new("src/main.rs")), Language::Rust);
        assert_eq!(Language::detect(Path::new("App.tsx")), Language::TypeScript);
        assert_eq!(Language::detect(Path::new("README.md")), Language::Markdown);
        assert_eq!(Language::detect(Path::new("Dockerfile")), Language::Shell);
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(2048), "2.0 KiB");
    }

    #[test]
    fn tokenizes_rust_and_tracks_block_comments() {
        let mut block = false;
        let line1 = tokenize_line(
            "pub fn demo() -> String { /* start",
            Language::Rust,
            &mut block,
        );
        assert!(block);
        assert!(line1.iter().any(|t| t.kind == TokenKind::Keyword));
        assert!(line1.iter().any(|t| t.kind == TokenKind::Type));
        assert!(line1.iter().any(|t| t.kind == TokenKind::Comment));

        let line2 = tokenize_line("still comment */ let x = 42;", Language::Rust, &mut block);
        assert!(!block);
        assert!(line2.iter().any(|t| t.kind == TokenKind::Comment));
        assert!(line2.iter().any(|t| t.kind == TokenKind::Number));
    }

    #[test]
    fn parses_bounded_inert_markdown_blocks() {
        let md = "# Title\n\n> quote\n\n- bullet\n1. step\n\n```rs\nfn a() {}\n```\n\n---\n\nplain";
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 7);
        assert_eq!(
            blocks[0],
            MdBlock::Heading {
                level: 1,
                text: "Title".into()
            }
        );
        assert_eq!(blocks[1], MdBlock::Quote("quote".into()));
        assert_eq!(blocks[2], MdBlock::Bullet("bullet".into()));
        assert_eq!(
            blocks[3],
            MdBlock::Ordered {
                marker: "1.".into(),
                text: "step".into()
            }
        );
        assert!(matches!(blocks[4], MdBlock::Code { ref lang, .. } if lang == "rs"));
        assert_eq!(blocks[5], MdBlock::Rule);
        assert_eq!(blocks[6], MdBlock::Paragraph("plain".into()));
    }
}
