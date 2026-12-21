//! Visible local Codex artifact links. The terminal owns gesture validation;
//! link detection never touches the filesystem or trusts a hidden OSC target.
use std::path::{Component, Path, PathBuf};

const PREFIX: &str = "sandbox:/mnt/data/";
const INVALID: &str = "无法预览：请使用 /mnt/data 下的本地文件链接。";
const MISSING: &str = "无法预览：本机找不到此文件，或文件不可读。";

/// The index counts Unicode scalars in the displayed text, not bytes or cells.
pub(crate) fn link_at(line: &str, char_index: usize) -> Option<&str> {
    if !line.contains(PREFIX) {
        return None;
    }
    let (hit, _) = line.char_indices().nth(char_index)?;
    let start = line
        .match_indices(PREFIX)
        .map(|(i, _)| i)
        .take_while(|&i| i <= hit)
        .last()?;
    let prev = line[..start].chars().next_back();
    if prev.is_some_and(|c| c.is_ascii_alphanumeric() || "/:._-=%".contains(c)) {
        return None;
    }
    let rest = &line[start..];
    let path = rest.strip_prefix(PREFIX)?;
    let wrapped = matches!(prev, Some('(' | '（' | '<'));
    let mut depth = 0;
    let mut end = path.len();
    for (i, c) in path.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth != 0 => depth -= 1,
            ')' | '）' | '>' | ']' | '】' | '"' | '”' | '\'' | '’' | '↵' | '│' | '┃'
            | '\u{0060}' => {
                end = i;
                break;
            }
            _ if c.is_control()
                || (!wrapped && (c.is_whitespace() || "，；。！？、".contains(c))) =>
            {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let name = path[..end]
        .trim_end_matches(|c: char| c.is_whitespace() || ".,;:!?，。；：！？、".contains(c));
    let size = PREFIX.len() + name.len();
    (!name.is_empty() && size <= 4096 && hit < start + size).then_some(&rest[..size])
}

fn resolve(root: &Path, uri: &str) -> Result<PathBuf, &'static str> {
    let raw = uri.strip_prefix(PREFIX).ok_or(INVALID)?;
    let raw = raw.split_once('#').map_or(raw, |(s, _)| s);
    if raw.is_empty() || raw.len() > 4096 || raw.contains('?') {
        return Err(INVALID);
    }
    let mut bytes = Vec::with_capacity(raw.len());
    let mut input = raw.bytes();
    while let Some(b) = input.next() {
        if b == b'%' {
            let mut hex = || {
                input
                    .next()
                    .and_then(|c| (c as char).to_digit(16))
                    .ok_or(INVALID)
            };
            bytes.push((hex()? * 16 + hex()?) as u8);
        } else {
            bytes.push(b);
        }
    }
    let value = std::str::from_utf8(&bytes).map_err(|_| INVALID)?;
    if value.chars().any(char::is_control)
        || value.contains('\\')
        || Path::new(value)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(INVALID);
    }
    let path = root.join(value).canonicalize().map_err(|_| MISSING)?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(INVALID);
    }
    let ext = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        ext.as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "bmp"
            | "avif"
            | "tif"
            | "tiff"
            | "svg"
            | "pdf"
            | "txt"
            | "md"
            | "markdown"
            | "log"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "doc"
            | "docx"
            | "xlsx"
            | "xls"
            | "pptx"
            | "zip"
            | "mp4"
            | "webm"
            | "mov"
            | "wav"
            | "mp3"
    ) {
        return Err("此文件类型不支持单击预览。");
    }
    Ok(path)
}

pub(crate) fn open(uri: &str) -> Result<(), &'static str> {
    let path = resolve(Path::new("/mnt/data"), uri)?;
    super::launch_system(&path).map_err(|_| "无法启动系统默认查看器。")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_link_only_with_cjk_emoji_and_adjacent_delimiters() {
        let uri = "sandbox:/mnt/data/Supersonic-stop-1221/visual/audit1.jpg";
        let prefix = "☁️ 查看全身姿态对比 (";
        let row = format!("{prefix}{uri})。");
        let start = prefix.chars().count();
        for i in 0..row.chars().count() {
            assert_eq!(
                link_at(&row, i),
                (start..start + uri.len()).contains(&i).then_some(uri)
            );
        }
        let pair = "(sandbox:/mnt/data/中文 (1).csv) (sandbox:/mnt/data/实验.md)";
        assert_eq!(link_at(pair, 20), Some("sandbox:/mnt/data/中文 (1).csv"));
        assert_eq!(
            link_at(pair, pair.chars().count() - 2),
            Some("sandbox:/mnt/data/实验.md")
        );
        assert_eq!(link_at("https://x/sandbox:/mnt/data/x.jpg", 25), None);
        assert_eq!(link_at("sandbox:/tmp/image.png", 10), None);
    }

    #[test]
    fn encoded_artifacts_are_confined_to_regular_files() {
        let tmp = std::env::temp_dir().join(format!("codex-link-test-{}", std::process::id()));
        std::fs::create_dir(&tmp).unwrap();
        let root = tmp.canonicalize().unwrap();
        let path = root.join("图 1.jpg");
        std::fs::write(&path, b"test").unwrap();
        std::fs::write(root.join("run.desktop"), b"test").unwrap();
        assert_eq!(
            resolve(&root, "sandbox:/mnt/data/%E5%9B%BE%201.jpg").unwrap(),
            path
        );
        for name in [
            "../x",
            "%2e%2e/x",
            "%2fetc/passwd",
            "%00",
            "bad%ff",
            "run.desktop",
            "missing.jpg",
            "./",
        ] {
            assert!(resolve(&root, &format!("{PREFIX}{name}")).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hosts", root.join("escape.md")).unwrap();
            assert_eq!(resolve(&root, "sandbox:/mnt/data/escape.md"), Err(INVALID));
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
