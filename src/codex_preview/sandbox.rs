//! Visible local Codex artifact links. The terminal owns gesture validation;
//! link detection never touches the filesystem or trusts a hidden OSC target.
use jterm_core::artifact_uri::{artifact_path, unsafe_character, visible_uri, INVALID, PREFIX};
use std::path::{Path, PathBuf};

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
    if prev.is_some_and(|c| {
        c.is_ascii_alphanumeric()
            || "/:._-=%".contains(c)
            || (!c.is_ascii_whitespace() && unsafe_character(c))
    }) {
        return None;
    }
    let markdown = line[..start]
        .strip_suffix("](")
        .is_some_and(|label| label.contains('['));
    let uri = visible_uri(&line[start..], prev, markdown)?;
    (hit < start + uri.len()).then_some(uri)
}

fn resolve(root: &Path, uri: &str) -> Result<PathBuf, &'static str> {
    let value = artifact_path(uri)?;
    let path = root
        .join(value.as_ref())
        .canonicalize()
        .map_err(|_| MISSING)?;
    if !path.starts_with(root)
        || !path.is_file()
        || path
            .to_str()
            .is_none_or(|s| s.chars().any(unsafe_character))
    {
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
    use jterm_core::artifact_uri::MAX_URI;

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
    fn nested_brackets_and_quoted_spaces_belong_only_to_the_visible_uri() {
        let uri = "sandbox:/mnt/data/总结（修订 [第2版]） (A, B).pdf#page=2";
        for (left, right) in [
            ("见（", "）。"),
            ("下载【", "】！"),
            ("附件 “", "”，请查看"),
            ("查看「", "」"),
            ("file: \u{0060}", "\u{0060};"),
            ("[report](", ")"),
        ] {
            let row = format!("{left}{uri}{right}");
            let first = left.chars().count();
            let end = first + uri.chars().count();
            assert_eq!(link_at(&row, first - 1), None);
            assert_eq!(link_at(&row, first), Some(uri));
            assert_eq!(link_at(&row, end - 1), Some(uri));
            assert_eq!(link_at(&row, end), None);
        }
        let a = "sandbox:/mnt/data/表（甲 第二版）.csv";
        let b = "sandbox:/mnt/data/second,part.md";
        for delimiter in [",", ";", "，", "；", "、", "。"] {
            let row = format!("{a}{delimiter}{b}.");
            let boundary = a.chars().count();
            assert_eq!(link_at(&row, 1), Some(a));
            assert_eq!(link_at(&row, boundary), None);
            assert_eq!(link_at(&row, boundary + 1), Some(b));
        }
    }

    #[test]
    fn markdown_titles_do_not_extend_a_link_or_change_literal_quoted_filenames() {
        let uri = "sandbox:/mnt/data/report v2.pdf";
        for title in ["\"下载报告\"", "'50%'", "\"下载(1)\""] {
            let row = format!("[报告]({uri} {title})");
            assert_eq!(link_at(&row, 5), Some(uri));
            assert_eq!(link_at(&row, 5 + uri.len() + 1), None);
            let literal = format!("{uri} {title}");
            if !title.contains('%') {
                assert_eq!(link_at(&format!("({literal})"), 1), Some(literal.as_str()));
            }
        }
    }

    #[test]
    fn hover_and_open_reject_malformed_or_invisible_paths_before_io() {
        for name in [
            "x%2",
            "x%gg.md",
            "%ff.md",
            "%00.png",
            "%2Ftmp/x.md",
            "..%2Fx.md",
            "x%5cy.pdf",
            "x.pdf?query",
            "x\u{202e}.pdf",
            "x.pdf\u{200b}.txt",
            "x�.md",
            "x%E2%80%AE.pdf",
            "x%EF%BF%B9.png",
            "x.pdf#%E2%80%8B",
            "x.pdf\u{7}.png",
        ] {
            let uri = format!("{PREFIX}{name}");
            assert_eq!(link_at(&uri, 1), None, "{name:?}");
            assert_eq!(artifact_path(&uri), Err(INVALID), "{name:?}");
        }
        let long = format!("{PREFIX}{}.md", "x".repeat(MAX_URI));
        assert_eq!(link_at(&long, 1), None);
        assert_eq!(artifact_path(&long), Err(INVALID));
        let encoded = "sandbox:/mnt/data/%23notes%20%2523%3F.txt#L4";
        assert_eq!(link_at(encoded, 1), Some(encoded));
        assert_eq!(artifact_path(encoded).unwrap(), "#notes %23?.txt");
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
            let hidden = root.join("s\u{200b}ample.md");
            std::fs::write(&hidden, b"test").unwrap();
            std::os::unix::fs::symlink(hidden, root.join("alias.md")).unwrap();
            assert_eq!(resolve(&root, "sandbox:/mnt/data/alias.md"), Err(INVALID));
        }
        std::fs::remove_dir_all(tmp).unwrap();
    }
}
