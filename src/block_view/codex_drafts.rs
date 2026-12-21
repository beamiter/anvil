//! One in-memory draft book per project window. Keeping the actual GTK
//! buffer with its thread also isolates undo, selection and delayed paste.
use jterm_core::codex_ide::{Attachment, PastedImage};
use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};

const MAX_IMAGES: usize = 8;

pub(crate) struct Draft<B> {
    pub buffer: B,
    pub images: Vec<Attachment>,
}

impl<B> Draft<B> {
    fn new(buffer: B) -> Self {
        Self {
            buffer,
            images: Vec::new(),
        }
    }
}

struct Pending<B> {
    revision: u64,
    last_user_id: u64,
    draft: Draft<B>,
}

pub(crate) struct Drafts<B> {
    project: PathBuf,
    thread: Option<String>,
    parked: HashMap<Option<String>, Draft<B>>,
    pub active: Draft<B>,
    pending: Option<Pending<B>>,
    // Local review only. No path from this collection to the app server.
    saved: HashMap<Option<String>, VecDeque<Draft<B>>>,
    generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Unchanged,
    ReplaceBuffer,
    Unconfirmed,
    LateEdit,
}

pub(crate) struct Frame<'a> {
    pub thread: Option<&'a str>,
    pub revision: u64,
    pub last_user_id: u64,
    pub finished: bool,
}

impl<B> Drafts<B> {
    pub fn new(project: PathBuf, buffer: B) -> Self {
        Self {
            project,
            thread: None,
            parked: HashMap::new(),
            active: Draft::new(buffer),
            pending: None,
            saved: HashMap::new(),
            generation: 0,
        }
    }

    pub fn owns(&self, project: &str, thread: Option<&str>) -> bool {
        self.project == Path::new(project) && self.thread.as_deref() == thread
    }

    pub fn has_drafts(&self, has_text: bool) -> bool {
        has_text
            || !self.active.images.is_empty()
            || !self.parked.is_empty()
            || self.pending.is_some()
            || !self.saved.is_empty()
    }

    pub fn parked_for(&self, thread: Option<&str>) -> bool {
        if self.thread.as_deref() == thread {
            return false;
        }
        let key = thread.map(str::to_owned);
        self.parked.contains_key(&key) || self.saved.contains_key(&key)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn thread_id(&self) -> Option<&str> {
        self.thread.as_deref()
    }

    pub fn sending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn pending_buffer(&self) -> Option<&B> {
        self.pending.as_ref().map(|pending| &pending.draft.buffer)
    }

    pub fn submitted(&mut self, revision: u64, last_user_id: u64, next_buffer: B) {
        debug_assert!(!self.sending());
        self.generation += 1;
        self.pending = Some(Pending {
            revision,
            last_user_id,
            draft: std::mem::replace(&mut self.active, Draft::new(next_buffer)),
        });
    }

    pub fn saved_count(&self) -> usize {
        self.saved.get(&self.thread).map_or(0, VecDeque::len)
    }

    pub fn cycle_saved(&mut self, has_text: bool) -> bool {
        let Some(saved) = self.saved.get_mut(&self.thread) else {
            return false;
        };
        let Some(next) = saved.pop_front() else {
            return false;
        };
        let old = std::mem::replace(&mut self.active, next);
        if has_text || !old.images.is_empty() {
            saved.push_back(old);
        }
        if saved.is_empty() {
            self.saved.remove(&self.thread);
        }
        self.generation += 1;
        true
    }

    pub fn assigning_thread(&self, next: &Option<String>) -> bool {
        self.thread.is_none()
            && next.is_some()
            && self.sending()
            && !self.parked.contains_key(next)
            && !self.saved.contains_key(next)
    }

    fn retain_pending(&mut self, has_text: bool) {
        if let Some(pending) = self.pending.take() {
            if has_text || !self.active.images.is_empty() {
                self.saved
                    .entry(self.thread.clone())
                    .or_default()
                    .push_back(pending.draft);
            } else {
                self.active = pending.draft;
                self.generation += 1;
            }
        }
    }

    /// A new client starts its own revision sequence. Never let it acknowledge
    /// a prompt queued by a previous process.
    pub fn disconnect(&mut self, has_text: bool) {
        self.retain_pending(has_text);
        self.generation += 1;
    }

    /// A successful queue operation is provisional. The core publishes the
    /// local echo as user ID 0 and assigns new, increasing IDs on server events.
    pub fn reconcile(
        &mut self,
        frame: Frame<'_>,
        has_text: bool,
        edited_since_submit: bool,
        new_buffer: impl FnOnce() -> B,
    ) -> Change {
        if self.thread.as_deref() != frame.thread {
            let next = frame.thread.map(str::to_owned);
            if self.assigning_thread(&next) {
                // First send: assigning the thread keeps the same next draft,
                // including IME, open chooser and any earlier unsent drafts.
                if let Some(saved) = self.saved.remove(&None) {
                    self.saved.insert(next.clone(), saved);
                }
                self.thread = next;
            } else {
                self.generation += 1;
                let pending = self.sending();
                self.retain_pending(has_text);
                let previous = std::mem::replace(&mut self.thread, next);
                let next = self
                    .parked
                    .remove(&self.thread)
                    .unwrap_or_else(|| Draft::new(new_buffer()));
                let previous_draft = std::mem::replace(&mut self.active, next);
                if has_text || pending || !previous_draft.images.is_empty() {
                    self.parked.insert(previous, previous_draft);
                }
                return Change::ReplaceBuffer;
            }
        }
        if let Some(pending) = &self.pending {
            if frame.revision > pending.revision {
                if self.thread.is_some() && frame.last_user_id > pending.last_user_id {
                    if edited_since_submit {
                        self.retain_pending(has_text);
                        return Change::LateEdit;
                    }
                    self.pending = None;
                } else if frame.finished {
                    self.retain_pending(has_text);
                    return Change::Unconfirmed;
                }
            }
        }
        Change::Unchanged
    }

    pub fn attach(&mut self, generation: u64, path: &Path) -> Result<(), &'static str> {
        if self.generation != generation {
            return Err("会话已变化，请重新选择图片。");
        }
        let path = Attachment::File(image_path(&self.project, path)?);
        if self.active.images.contains(&path) {
            return Err("这张图片已附加。");
        }
        if self.active.images.len() >= MAX_IMAGES {
            return Err("每条消息最多附加 8 张图片。");
        }
        self.active.images.push(path);
        Ok(())
    }

    pub fn paste(&mut self, generation: u64, image: PastedImage) -> Result<(), String> {
        if generation != self.generation {
            return Err("会话或草稿已变化，请重新粘贴。".into());
        }
        Attachment::paste_into(&mut self.active.images, image)
    }

    pub fn images_for_send(&self) -> Result<Vec<Attachment>, &'static str> {
        for item in &self.active.images {
            let Attachment::File(path) = item else {
                continue;
            };
            if image_path(&self.project, Path::new(path))? != *path {
                return Err("图片路径已变化，请移除后重新选择。");
            }
        }
        Ok(self.active.images.clone())
    }
}

fn image_path(project: &Path, path: &Path) -> Result<String, &'static str> {
    const INVALID: &str = "请选择当前项目内可访问的 PNG、JPEG、WebP 或 GIF 图片。";
    // The core trims the supplied path. Only pass exact, lossless spellings.
    // Check both names so symlinks cannot bypass the workspace/image rules.
    let valid = |path: &Path| {
        let Ok(relative) = path.strip_prefix(project) else {
            return false;
        };
        let Some(raw) = path.to_str() else {
            return false;
        };
        path.is_absolute()
            && raw.len() <= 2048
            && raw.trim() == raw
            && !raw.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(name) if name != ".git"))
            && matches!(
                path.extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("png" | "jpg" | "jpeg" | "webp" | "gif")
            )
    };
    if !valid(path) {
        return Err(INVALID);
    }
    let canonical = path.canonicalize().map_err(|_| INVALID)?;
    if !valid(&canonical) || !canonical.is_file() {
        return Err(INVALID);
    }
    canonical
        .into_os_string()
        .into_string()
        .map_err(|_| INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn book() -> Drafts<String> {
        Drafts::new("/project".into(), String::new())
    }

    fn observe(
        book: &mut Drafts<String>,
        thread: Option<&str>,
        revision: u64,
        last_user_id: u64,
        finished: bool,
    ) -> Change {
        book.reconcile(
            Frame {
                thread,
                revision,
                last_user_id,
                finished,
            },
            !book.active.buffer.is_empty(),
            false,
            String::new,
        )
    }

    #[test]
    fn new_and_existing_drafts_keep_separate_buffers_and_images() {
        let mut book = book();
        book.active.buffer = " 新对话\n🤖 ".into();
        book.active.images.push("/project/new.png".into());
        assert_eq!(
            observe(&mut book, Some("a"), 1, 4, true),
            Change::ReplaceBuffer
        );
        assert!(book.active.buffer.is_empty() && book.active.images.is_empty());
        assert!(book.has_drafts(false));
        assert!(book.parked_for(None));
        assert!(!book.parked_for(Some("a")));
        assert!(book.owns("/project", Some("a")));
        assert!(!book.owns("/other", Some("a")));
        assert!(!book.owns("/project", None));
        book.active.images.push("/project/a.gif".into());
        observe(&mut book, Some("b"), 2, 7, true);
        assert!(book.parked_for(Some("a")));
        assert!(book.active.images.is_empty());
        book.active.buffer = "B".into();
        observe(&mut book, None, 3, 0, true);
        assert_eq!(book.active.buffer, " 新对话\n🤖 ");
        assert_eq!(book.active.images, [Attachment::from("/project/new.png")]);
        observe(&mut book, Some("a"), 4, 9, true);
        assert!(book.active.buffer.is_empty());
        assert_eq!(book.active.images, [Attachment::from("/project/a.gif")]);
        observe(&mut book, Some("b"), 5, 11, true);
        assert_eq!(book.active.buffer, "B");
        assert!(book.active.images.is_empty());
    }

    #[test]
    fn empty_navigation_and_failed_resume_do_not_create_or_clear_drafts() {
        let mut book = book();
        observe(&mut book, Some("a"), 1, 8, true);
        observe(&mut book, None, 2, 0, true);
        assert!(!book.has_drafts(false));
        book.active.buffer = "unsent".into();
        assert_eq!(observe(&mut book, None, 3, 0, true), Change::Unchanged);
        assert_eq!(book.active.buffer, "unsent");
        assert!(book.has_drafts(true));
    }

    #[test]
    fn assigning_thread_id_or_echoing_locally_does_not_confirm_delivery() {
        let mut book = book();
        book.active.buffer = "first turn".into();
        book.active.images.push("/project/first.png".into());
        book.submitted(3, 0, String::new());
        assert_eq!(observe(&mut book, None, 3, 0, true), Change::Unchanged);
        assert_eq!(
            observe(&mut book, Some("a"), 4, 0, false),
            Change::Unchanged
        );
        assert!(book.sending());
        assert_eq!(
            observe(&mut book, Some("a"), 5, 0, true),
            Change::Unconfirmed
        );
        assert_eq!(book.active.buffer, "first turn");
        assert_eq!(book.active.images, [Attachment::from("/project/first.png")]);
        assert!(!book.sending());
        book.submitted(5, 0, String::new());
        assert_eq!(
            observe(&mut book, Some("a"), 6, 23, false),
            Change::Unchanged
        );
        assert!(!book.has_drafts(false));
        assert!(book.active.buffer.is_empty());
        assert!(book.active.images.is_empty());
    }

    #[test]
    fn a_newer_server_item_is_required_and_cannot_erase_late_edits() {
        let mut book = book();
        observe(&mut book, Some("a"), 3, 12, true);
        book.active.buffer = "same message".into();
        book.submitted(3, 12, String::new());
        assert_eq!(
            observe(&mut book, Some("a"), 4, 12, false),
            Change::Unchanged
        );
        assert!(book.sending());
        book.pending
            .as_mut()
            .unwrap()
            .draft
            .buffer
            .push_str(" + delayed paste");
        book.active.buffer.push_str("next draft");
        assert_eq!(
            book.reconcile(
                Frame {
                    thread: Some("a"),
                    revision: 5,
                    last_user_id: 14,
                    finished: true
                },
                true,
                true,
                String::new
            ),
            Change::LateEdit
        );
        assert!(!book.sending());
        assert_eq!(book.active.buffer, "next draft");
        assert!(book.cycle_saved(true));
        assert_eq!(book.active.buffer, "same message + delayed paste");
    }

    #[test]
    fn next_draft_survives_assignment_ack_and_turn_completion() {
        let mut book = book();
        book.active.buffer = "first".into();
        book.active.images.push("first.png".into());
        book.submitted(1, 0, String::new());
        let generation = book.generation();
        assert!(book.active.buffer.is_empty() && book.active.images.is_empty());
        assert_eq!(book.pending_buffer().unwrap(), "first");
        book.active.buffer = "second".into();
        book.active.images.push("second.png".into());
        observe(&mut book, Some("a"), 2, 0, false);
        assert!(book.sending());
        observe(&mut book, Some("a"), 3, 10, false);
        assert!(!book.sending());
        observe(&mut book, Some("a"), 4, 10, true);
        assert_eq!(book.generation(), generation);
        assert_eq!(book.active.buffer, "second");
        assert_eq!(book.active.images, [Attachment::from("second.png")]);
        assert!(!book.cycle_saved(true));
    }

    #[test]
    fn repeated_failures_keep_all_drafts_local_to_their_thread() {
        let mut book = book();
        book.active.buffer = "first".into();
        book.active.images.push("first.png".into());
        book.submitted(1, 0, String::new());
        book.active.buffer = "second".into();
        observe(&mut book, None, 2, 0, true);
        book.submitted(2, 0, String::new());
        book.active.images.push("next-only.png".into());
        observe(&mut book, Some("a"), 3, 0, false);
        observe(&mut book, Some("a"), 4, 0, true);
        assert_eq!(book.saved_count(), 2);
        observe(&mut book, Some("b"), 5, 0, true);
        assert_eq!(book.saved_count(), 0);
        assert!(book.has_drafts(false));
        observe(&mut book, Some("a"), 6, 0, true);
        assert_eq!(book.active.images, [Attachment::from("next-only.png")]);
        assert!(book.cycle_saved(false));
        assert_eq!(book.active.buffer, "first");
        assert_eq!(book.active.images, [Attachment::from("first.png")]);
        assert!(book.cycle_saved(true));
        assert_eq!(book.active.buffer, "second");
        book.active.buffer.clear();
        assert!(book.cycle_saved(false));
        assert_eq!(book.active.images, [Attachment::from("next-only.png")]);
        assert_eq!(book.saved_count(), 1);
        book.active.images.clear();
        observe(&mut book, Some("b"), 7, 0, true);
        assert!(book.parked_for(Some("a")));
        assert!(!book.parked_for(None));
        observe(&mut book, Some("a"), 8, 0, true);
        assert!(!book.parked_for(Some("a")));
        assert!(book.cycle_saved(false));
        assert_eq!(book.active.buffer, "first");
        assert_eq!(book.saved_count(), 0);
    }

    #[test]
    fn foreign_thread_or_new_client_cannot_acknowledge_an_old_send() {
        let mut book = book();
        observe(&mut book, Some("a"), 1, 2, true);
        book.active.buffer = "draft".into();
        book.submitted(1, 2, String::new());
        observe(&mut book, Some("b"), 2, 20, true);
        assert!(book.active.buffer.is_empty());
        observe(&mut book, Some("a"), 3, 21, true);
        assert_eq!(book.active.buffer, "draft");
        book.submitted(3, 21, String::new());
        book.disconnect(false);
        observe(&mut book, None, 1, 0, true);
        observe(&mut book, Some("a"), 7, 23, true);
        assert_eq!(book.active.buffer, "draft");
    }

    struct TempProject(PathBuf);

    impl TempProject {
        fn new() -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("codex-draft-{}-{stamp}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn stale_chooser_response_duplicates_and_ninth_image_are_refused() {
        let root = TempProject::new();
        let mut book = Drafts::new(root.0.clone(), String::new());
        let ticket = book.generation();
        let first = root.0.join("0.PNG");
        fs::write(&first, []).unwrap();
        observe(&mut book, Some("a"), 1, 3, true);
        observe(&mut book, None, 2, 0, true);
        assert!(book.attach(ticket, &first).is_err());
        let current = book.generation();
        for i in 0..=MAX_IMAGES {
            let file = root.0.join(format!("{i}.PNG"));
            fs::write(&file, []).unwrap();
            assert_eq!(book.attach(current, &file).is_ok(), i < MAX_IMAGES);
            if i == 0 {
                assert!(book.attach(current, &first).is_err());
            }
        }
        assert_eq!(book.images_for_send().unwrap().len(), MAX_IMAGES);
        fs::remove_file(first).unwrap();
        assert!(book.images_for_send().is_err());
        assert_eq!(book.active.images.len(), MAX_IMAGES);
    }

    #[cfg(unix)]
    #[test]
    fn attachment_names_cannot_be_trimmed_or_disguised_by_an_alias() {
        use std::os::unix::fs::symlink;
        let root = TempProject::new();
        let canonical = root.0.join("ok.png");
        fs::write(&canonical, []).unwrap();
        let whitespace = root.0.join("ok.png ");
        fs::write(&whitespace, []).unwrap();
        assert!(image_path(&root.0, &whitespace).is_err());
        let alias = root.0.join("alias.png");
        symlink(&whitespace, &alias).unwrap();
        assert!(image_path(&root.0, &alias).is_err());
        for name in [
            "alias.png ",
            "alias.png\u{3000}",
            "alias.txt",
            "bad\u{202e}alias.png",
        ] {
            let alias = root.0.join(name);
            symlink(&canonical, &alias).unwrap();
            assert!(image_path(&root.0, &alias).is_err());
        }
        let inside = root.0.join("safe alias.PNG");
        symlink(&canonical, &inside).unwrap();
        let mut book = Drafts::new(root.0.clone(), String::new());
        book.attach(book.generation(), &inside).unwrap();
        assert!(book.attach(book.generation(), &canonical).is_err());
        assert_eq!(
            book.images_for_send().unwrap(),
            [Attachment::from(canonical.to_str().unwrap())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn files_must_stay_in_project_including_at_send_time() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;
        let root = TempProject::new();
        let project = root.0.join("work");
        fs::create_dir(&project).unwrap();
        fs::create_dir(project.join(".git")).unwrap();
        let mut book = Drafts::new(project.clone(), String::new());
        let outside = root.0.join("outside.gif");
        for path in [
            outside.clone(),
            project.join(".git/hidden.jpg"),
            project.join("fake.svg"),
            project.join("bad\nname.png"),
            project.join(std::ffi::OsStr::from_bytes(b"bad\xff.jpg")),
        ] {
            fs::write(&path, []).unwrap();
            assert!(book.attach(book.generation(), &path).is_err());
        }
        let selected = project.join("selected.webp");
        fs::write(&selected, []).unwrap();
        book.attach(book.generation(), &selected).unwrap();
        fs::remove_file(&selected).unwrap();
        symlink(&outside, &selected).unwrap();
        assert!(book.images_for_send().is_err());
        assert!(image_path(&project, &selected).is_err());
    }
}
