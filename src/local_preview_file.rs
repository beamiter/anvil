//! Bounded, nonexecuting local source preview. Caller must obtain local-file intent.
use std::io::{self, Read};
use std::path::Path;

pub const MAX_BYTES: u64 = 256 * 1024;

/// Resolve only the directory explicitly typed into the local confirmation UI.
/// Never consult terminal cwd, environment variables, home expansion or the OS cwd.
pub fn selected_local_path(candidate: &Path, directory: &str) -> io::Result<std::path::PathBuf> {
    use std::path::Component;
    let invalid = |p: &Path| {
        p.components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
    };
    if candidate.as_os_str().is_empty() || invalid(candidate) {
        return Err(io::Error::other("Parent paths are not previewed"));
    }
    if candidate.is_absolute() {
        return Ok(candidate.to_path_buf());
    }
    if directory.is_empty()
        || directory.len() > 4096
        || directory
            .chars()
            .any(|c| c.is_control() || jterm_core::review_input::is_visual_spoofing_character(c))
    {
        return Err(io::Error::other(
            "Enter an absolute directory on this machine",
        ));
    }
    let base = Path::new(directory);
    if !base.is_absolute() || invalid(base) || candidate.starts_with("~") {
        return Err(io::Error::other(
            "Choose a local directory without parent or home expansion",
        ));
    }
    let target = base.join(candidate);
    if target.as_os_str().len() > 4096 {
        return Err(io::Error::other("Local path is too long"));
    }
    Ok(target)
}

/// The caller chooses a small fixed input budget for its supported content type.
pub fn read_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    if !path.is_absolute() || max_bytes > 4 * 1024 * 1024 {
        return Err(io::Error::other(
            "Choose an absolute local path within the preview budget",
        ));
    }
    let file = open_without_symlink_components(path, max_bytes)?;
    let metadata = file.metadata().map_err(non_lookup_error)?;
    if !metadata.is_file() {
        return Err(io::Error::other("Only regular files can be previewed"));
    }
    if metadata.len() > max_bytes {
        return Err(size_error(max_bytes));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(non_lookup_error)?;
    if bytes.len() as u64 > max_bytes {
        return Err(size_error(max_bytes));
    }
    Ok(bytes)
}

fn size_error(limit: u64) -> io::Error {
    let message = if limit == MAX_BYTES {
        "Text preview exceeds the 256 KiB limit"
    } else {
        "PNG/JPEG preview exceeds the 4 MiB limit"
    };
    io::Error::other(message)
}

// Only original path-component lookup may report absence to a location fallback.
fn non_lookup_error(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        io::Error::other("Opened local file became unavailable")
    } else {
        error
    }
}

#[cfg(test)]
pub fn read_source(path: &Path) -> io::Result<String> {
    Ok(source_text(read_bounded(path, MAX_BYTES)?)?.display)
}

#[derive(Default)]
pub struct SourceText {
    pub display: String,
    // Displayed UTF-8 bytes per original scalar, zero at a line break.
    // At most MAX_BYTES entries, without retaining an unescaped copy.
    widths: Vec<u8>,
}

impl SourceText {
    fn line_widths(&self, line: usize) -> Option<&[u8]> {
        self.widths.split(|&n| n == 0).nth(line.checked_sub(1)?)
    }

    /// One-based column of the source scalar containing the display byte.
    /// Every byte in a rendered control escape belongs to the same column.
    pub fn source_column(&self, line: usize, mut byte: usize) -> Option<usize> {
        for (index, &width) in self.line_widths(line)?.iter().enumerate() {
            let width = usize::from(width);
            if byte < width {
                return Some(index + 1);
            }
            byte -= width;
        }
        None
    }

    /// Resolve one-based source coordinates to a byte range within the
    /// displayed line. An invalid column returns the actual line length.
    pub fn column_bytes(
        &self,
        line: usize,
        column: usize,
    ) -> Result<std::ops::Range<usize>, usize> {
        let widths = self.line_widths(line).ok_or(0usize)?;
        let index = column.checked_sub(1).ok_or(widths.len())?;
        let width = *widths.get(index).ok_or(widths.len())?;
        let start = widths[..index]
            .iter()
            .map(|&n| usize::from(n))
            .sum::<usize>();
        Ok(start..start + usize::from(width))
    }
}

pub fn source_text(bytes: Vec<u8>) -> io::Result<SourceText> {
    if bytes.len() as u64 > MAX_BYTES || bytes.contains(&0) {
        return Err(io::Error::other(
            "Preview is too large or contains binary data",
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| io::Error::other("Preview requires UTF-8 source text"))?;
    // Display CRLF as one line break without rewriting the source file.
    // Lone CR remains a visible escape; it must never act as cursor movement.
    let text = text.replace("\r\n", "\n");
    // Render controls explicitly, including bidi direction and invisible formatting.
    // GTK starts another display row at U+2028 and a paragraph at U+2029.
    // Only LF should advance the source gutter.
    let mut display = String::with_capacity(text.len());
    let mut widths = Vec::with_capacity(text.len());
    for c in text.chars() {
        let start = display.len();
        if (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            display.extend(c.escape_unicode());
        } else {
            display.push(c);
        }
        widths.push(if c == '\n' {
            0
        } else {
            (display.len() - start) as u8
        });
    }
    Ok(SourceText { display, widths })
}

#[cfg(target_os = "linux")]
fn open_without_symlink_components(path: &Path, max_bytes: u64) -> io::Result<std::fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;
    let components = path.components().collect::<Vec<_>>();
    if components.first() != Some(&Component::RootDir) || components.len() < 2 {
        return Err(io::Error::other("Expected an absolute regular file path"));
    }
    // Each open is relative to an owned directory FD; replacing path components
    // cannot redirect a later open through a newly inserted symlink.
    let root = CString::new("/").unwrap();
    let raw = unsafe {
        nix::libc::open(
            root.as_ptr(),
            nix::libc::O_RDONLY | nix::libc::O_DIRECTORY | nix::libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut directory = unsafe { OwnedFd::from_raw_fd(raw) };
    for (index, component) in components.iter().enumerate().skip(1) {
        let Component::Normal(name) = component else {
            return Err(io::Error::other(
                "Preview does not resolve parent components",
            ));
        };
        let name =
            CString::new(name.as_bytes()).map_err(|_| io::Error::other("Invalid local path"))?;
        let final_component = index + 1 == components.len();
        let flags = nix::libc::O_PATH
            | nix::libc::O_CLOEXEC
            | nix::libc::O_NOFOLLOW
            | if final_component {
                0
            } else {
                nix::libc::O_DIRECTORY
            };
        let raw = unsafe { nix::libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let opened = unsafe { OwnedFd::from_raw_fd(raw) };
        if final_component {
            let source = std::fs::File::from(opened);
            let before = source.metadata().map_err(non_lookup_error)?;
            if !before.is_file() {
                return Err(io::Error::other("Only regular files can be previewed"));
            }
            if before.len() > max_bytes {
                return Err(size_error(max_bytes));
            }
            use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
            // This is our still-owned descriptor, not a second lookup of the input path.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC)
                .open(format!("/proc/self/fd/{}", source.as_raw_fd()))
                .map_err(non_lookup_error)?;
            let after = file.metadata().map_err(non_lookup_error)?;
            if !after.is_file() || before.dev() != after.dev() || before.ino() != after.ino() {
                return Err(io::Error::other("Local file identity changed"));
            }
            return Ok(file);
        }
        directory = opened;
    }
    Err(io::Error::other("Expected a regular file"))
}

#[cfg(not(target_os = "linux"))]
fn open_without_symlink_components(_: &Path, _: u64) -> io::Result<std::fs::File> {
    Err(io::Error::other(
        "Safe local preview is only supported on Linux",
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn post_lookup_absence_is_not_a_fallback_signal() {
        assert_eq!(
            super::non_lookup_error(std::io::Error::from(std::io::ErrorKind::NotFound)).kind(),
            std::io::ErrorKind::Other
        );
        assert_eq!(
            super::non_lookup_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn unicode_separators_do_not_create_extra_display_rows_or_source_lines() {
        let original = "a\u{2028}b\u{2029}c\r\nsecond\nthird";
        let displayed = super::source_text(original.as_bytes().to_vec()).unwrap();
        assert_eq!(
            displayed.display.lines().collect::<Vec<_>>(),
            ["a\\u{2028}b\\u{2029}c", "second", "third"]
        );
        assert_eq!(displayed.column_bytes(1, 2), Ok(1..9));
        assert_eq!(displayed.column_bytes(1, 5), Ok(18..19));
    }

    #[test]
    fn source_columns_distinguish_unicode_controls_and_literal_escapes() {
        let source =
            super::source_text("a\r\n中🙂e\u{301}\t\u{1b}X\n\\u{1b}X\n".as_bytes().to_vec())
                .unwrap();
        let line = source.display.lines().nth(1).unwrap();
        for (index, expected) in ["中", "🙂", "e", "\u{301}", "\t", "\\u{1b}", "X"]
            .iter()
            .enumerate()
        {
            let bytes = source.column_bytes(2, index + 1).unwrap();
            assert_eq!(&line[bytes.clone()], *expected);
            for offset in bytes {
                assert_eq!(source.source_column(2, offset), Some(index + 1));
            }
        }
        assert_eq!(source.source_column(2, line.len()), None);
        assert_eq!(source.source_column(3, 6), Some(7));
        assert_eq!(source.source_column(4, 0), None);
        assert_eq!(source.source_column(0, 0), None);
        assert_eq!(source.column_bytes(2, 8), Err(7));
        assert_eq!(source.column_bytes(3, 1), Ok(0..1));
        assert_eq!(source.column_bytes(4, 1), Err(0));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn crlf_display_preserves_line_numbers_and_original_bytes() {
        let dir = std::env::temp_dir().join(format!("anvil-preview-crlf-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("source.md");
        let original = "first\r\nsecond\nthird\r\r\nfourth\rtail\t\u{1b}\u{202e}\r\n";
        std::fs::write(&path, original.as_bytes()).unwrap();
        let displayed = read_source(&path).unwrap();
        assert_eq!(
            displayed,
            "first\nsecond\nthird\\u{d}\nfourth\\u{d}tail\t\\u{1b}\\u{202e}\n"
        );
        assert_eq!(
            displayed.matches('\n').count(),
            original.matches('\n').count()
        );
        assert_eq!(displayed.lines().nth(1), Some("second"));
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
        std::fs::remove_dir_all(dir).unwrap();
    }

    use super::*;
    #[test]
    fn relative_paths_require_an_explicit_local_directory() {
        assert_eq!(
            selected_local_path(Path::new("src/App.tsx"), "/chosen/project").unwrap(),
            Path::new("/chosen/project/src/App.tsx")
        );
        assert_eq!(
            selected_local_path(Path::new("./README.md"), "/chosen/project").unwrap(),
            Path::new("/chosen/project/./README.md")
        );
        assert_eq!(
            selected_local_path(Path::new("/tmp/source.md"), "").unwrap(),
            Path::new("/tmp/source.md")
        );
        for (path, base) in [
            ("src/a.md", ""),
            ("src/a.md", "relative"),
            ("../a.md", "/tmp"),
            ("src/../a.md", "/tmp"),
            ("a.md", "/tmp/../other"),
            ("~/a.md", "/tmp"),
            ("a.md", "/tmp/\nspoof"),
        ] {
            assert!(
                selected_local_path(Path::new(path), base).is_err(),
                "{path} {base}"
            );
        }
        assert!(selected_local_path(Path::new("a.md"), &format!("/{}", "a".repeat(4096))).is_err());
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn local_source_is_bounded_and_never_interpreted() {
        let dir = std::env::temp_dir().join(format!("forge-source-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.tsx");
        std::fs::write(&path, "<script>throw 1</script>\n\u{202e}").unwrap();
        assert_eq!(
            read_source(&path).unwrap(),
            "<script>throw 1</script>\n\\u{202e}"
        );
        std::fs::write(&path, [0]).unwrap();
        assert!(read_source(&path).is_err());
        std::fs::write(&path, vec![b'a'; MAX_BYTES as usize + 1]).unwrap();
        assert!(read_source(&path).is_err());
        assert!(read_source(&dir).is_err());
        assert!(read_source(Path::new("/dev/null")).is_err());
        let fifo = dir.join("pipe.md");
        use std::os::unix::ffi::OsStrExt;
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { nix::libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        assert!(read_source(&fifo).is_err());
        assert!(read_source(Path::new("relative.md")).is_err());
        #[cfg(unix)]
        {
            let link = dir.join("link.md");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_source(&link).is_err());
            let parent_link = dir.join("parent");
            std::os::unix::fs::symlink(&dir, &parent_link).unwrap();
            assert!(read_source(&parent_link.join("source.tsx")).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
