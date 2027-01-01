// Synced from jterm_core/adapters/terminal_remote by scripts/sync-terminal-remote.py.
//! Codex disclosures are part of the live TUI. A phone can request one of
//! the controls the owner published, never a mouse position or arbitrary bytes.
use super::super::wire::{CodexAction, CodexView, Disclosure};
use super::{Builder, Frame, Input, NativeTerminal, Reply, Terminal};
use jterm_engine::mouse::{MouseEncoding, MouseTracking};
use std::hash::{DefaultHasher, Hash, Hasher};

fn hosted_mouse(t: &Terminal) -> bool {
    t.mouse_report_profile()
        .is_some_and(|p| p.encoding == MouseEncoding::Sgr && p.tracking != MouseTracking::PressOnly)
}

fn native_mouse(t: &NativeTerminal) -> bool {
    let modes = t.protocol.modes();
    modes.contains(&1006)
        && !modes.contains(&1016)
        && [1000, 1002, 1003].iter().any(|mode| modes.contains(mode))
}

impl Frame {
    // Do not turn a prompt, active picker, approval or wrapped option into a
    // disclosure. Use only visible runs from the same redacted frame.
    fn codex_dialog(&self) -> bool {
        self.rows.iter().skip(self.history).any(|runs| {
            let s = runs
                .iter()
                .map(|r| r.0.as_str())
                .collect::<String>()
                .to_ascii_lowercase();
            let s = s.trim_start();
            s.starts_with("› /")
                || s.starts_with("❯ /")
                || s.starts_with("reverse-i-search:")
                || s.starts_with("keyboard shortcuts")
                || s.starts_with("type to find")
                || s.starts_with("browsing ·")
                || s.starts_with("find:")
                || s.contains("esc browse prompts")
                || s.contains("↵ rewind")
                || s.contains("esc cancel")
                || s.starts_with("select model")
                || s.contains("esc to cancel")
                || s.contains("enter to confirm")
                || s.contains("enter select")
                || s.contains("enter/tab insert")
                || s.contains("yes, proceed")
                || s.contains("allow once")
                || s.contains("确认执行")
                || s.contains("是否允许")
                || s.contains("允许一次")
                || s.contains("按 esc 取消")
                || ["› ", "❯ "].into_iter().any(|prefix| {
                    s.strip_prefix(prefix).is_some_and(|option| {
                        let number = option.trim_start_matches(|c: char| c.is_ascii_digit());
                        number.len() < option.len() && number.starts_with(['.', ')', '、'])
                    })
                })
        })
    }

    fn codex_pointer_surface(&self) -> bool {
        self.alternate && !self.clipped && self.rows.len() >= 4 && !self.codex_dialog()
    }

    // Escape means something entirely different in a dialog or while
    // composing. Only advertise it for an explicit return-to-bottom hint.
    fn codex_latest(&self) -> bool {
        self.alternate
            && self.rows.iter().rev().take(12).any(|row| {
                let line = row
                    .iter()
                    .map(|run| run.0.as_str())
                    .collect::<String>()
                    .to_ascii_lowercase();
                let text = line.trim();
                (text.starts_with("↓ back to bottom") && text.contains("esc"))
                    || text.starts_with("enter/esc latest")
            })
    }

    /// The CLI also owns pickers and transcript rewind prompts. A visible
    /// active composer is required for paste, even if the app still has
    /// bracketed paste enabled in one of those other views.
    fn codex_prompt(&self) -> bool {
        !self.clipped
            && !self.codex_latest()
            && self
                .rows
                .iter()
                .skip(self.history)
                .rev()
                // In inline mode, Codex may render at the top of a tall
                // terminal. Match the phone's removal of unpainted rows.
                .skip_while(|row| !self.alternate && row.is_empty())
                .take(12)
                .any(|row| {
                    row.iter().any(|run| run.3 & 16 != 0)
                        && row
                            .iter()
                            .map(|run| run.0.as_str())
                            .collect::<String>()
                            .trim_start()
                            .starts_with(['›', '❯'])
                })
            && !self.codex_dialog()
    }

    fn disclosure(&self, row: usize) -> Option<(Disclosure, usize)> {
        let line = self.rows.get(row)?;
        if line.iter().any(|r| r.3 & 16 != 0) {
            return None;
        }
        let text = line.iter().map(|r| r.0.as_str()).collect::<String>();
        let label = text.trim_start_matches(' ');
        let indent = text.len() - label.len();
        if indent > 16
            || indent >= self.cols
            || label
                .strip_prefix(['▸', '▾'])
                .and_then(|s| s.strip_prefix(' '))
                .is_none_or(|s| s.trim().is_empty())
        {
            return None;
        }
        // A short-lived geometry and content validator, never an identity.
        // Animation in a distant status line must not invalidate a tap.
        let mut h = DefaultHasher::new();
        (self.cols, self.rows.len(), row, text.trim_end()).hash(&mut h);
        let id = format!("{:016x}", h.finish());
        Some((Disclosure { row, id }, indent + 1))
    }

    fn publish_codex(&mut self, reports_mouse: bool) {
        let mouse = reports_mouse && self.codex_pointer_surface();
        let toggles = if mouse {
            (0..self.rows.len())
                .filter_map(|row| self.disclosure(row).map(|p| p.0))
                .collect()
        } else {
            Vec::new()
        };
        self.codex = Some(Box::new(CodexView {
            mouse,
            latest: mouse && self.codex_latest(),
            prompt: self.codex_prompt(),
            toggles,
        }));
    }

    fn pointer_bytes(&self, action: &CodexAction) -> Option<Vec<u8>> {
        if !self.codex_pointer_surface() {
            return None;
        }
        match action {
            CodexAction::Toggle { row, id } => {
                let (d, x) = self.disclosure(*row)?;
                if *id != d.id {
                    return None;
                }
                let y = row + 1;
                // Down and up travel in the same PTY admission.
                Some(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").into_bytes())
            }
            CodexAction::Scroll { lines } if (1..=16).contains(&lines.unsigned_abs()) => {
                let button = if *lines < 0 { 64 } else { 65 };
                // Inside the transcript, away from the prompt and status bar.
                let x = self.cols / 2 + 1;
                let y = self.rows.len() / 3 + 1;
                Some(
                    format!("\x1b[<{button};{x};{y}M")
                        .repeat(lines.unsigned_abs() as usize)
                        .into_bytes(),
                )
            }
            _ => None,
        }
    }
}

impl Reply {
    #[allow(dead_code)]
    pub(crate) fn for_hosted_codex(mut self, t: &Terminal, active: impl FnOnce() -> bool) -> Self {
        if let Self::Frame { frame } = &mut self {
            if t.bracketed_paste_framing().is_some()
                && frame.alternate == t.alternate_screen_active()
                && active()
            {
                frame.publish_codex(hosted_mouse(t));
            }
        }
        self
    }

    #[allow(dead_code)]
    pub(crate) fn for_native_codex(
        mut self,
        t: &NativeTerminal,
        active: impl FnOnce() -> bool,
    ) -> Self {
        if let Self::Frame { frame } = &mut self {
            if t.protocol.modes().contains(&2004) && active() {
                frame.publish_codex(native_mouse(t));
            }
        }
        self
    }
}

impl Input {
    pub(super) fn needs_view(&self) -> bool {
        matches!(
            self,
            Input::Codex {
                action: CodexAction::Latest
                    | CodexAction::Paste { .. }
                    | CodexAction::Slash
                    | CodexAction::Mention
            }
        )
    }

    fn check_view(&self, reply: Reply, mouse: bool) -> Option<()> {
        let Reply::Frame { frame } = reply else {
            return None;
        };
        let ok = match self {
            Input::Codex {
                action: CodexAction::Latest,
            } => mouse && frame.codex_pointer_surface() && frame.codex_latest(),
            _ => frame.codex_prompt(),
        };
        ok.then_some(())
    }

    pub(super) fn check_hosted_view(&self, t: &Terminal) -> Option<()> {
        if t.publication_held() {
            return None;
        }
        self.check_view(Reply::hosted(&t.frame().ok()?), hosted_mouse(t))
    }

    pub(super) fn check_native_view(&self, t: &NativeTerminal) -> Option<()> {
        if t.sync_output.active {
            return None;
        }
        self.check_view(Builder::native_grid(t)?.result(), native_mouse(t))
    }

    pub(super) fn pointer_action(&self) -> Option<&CodexAction> {
        match self {
            Input::Codex {
                action: a @ (CodexAction::Toggle { .. } | CodexAction::Scroll { .. }),
            } => Some(a),
            _ => None,
        }
    }

    pub(super) fn hosted_pointer(t: &Terminal, action: &CodexAction) -> Option<Vec<u8>> {
        if !t.alternate_screen_active() || !hosted_mouse(t) || t.publication_held() {
            return None;
        }
        let Reply::Frame { frame } = Reply::hosted(&t.frame().ok()?) else {
            return None;
        };
        frame.pointer_bytes(action)
    }

    pub(super) fn native_pointer(t: &NativeTerminal, action: &CodexAction) -> Option<Vec<u8>> {
        if !t.screen.use_alt_buffer || !native_mouse(t) || t.sync_output.active {
            return None;
        }
        let Reply::Frame { frame } = Builder::native_grid(t)?.result() else {
            return None;
        };
        frame.pointer_bytes(action)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Run;
    use super::*;
    fn fixture() -> Frame {
        let mut f = Builder::new(72, true, false).frame;
        f.rows = ["› Hello", "  ▸ Worked for 2s", "• Done", "› Ask Codex"]
            .into_iter()
            .map(|s| vec![Run(s.into(), -1, -1, 0)])
            .collect();
        f
    }
    #[test]
    fn clicks_bind_to_the_rendered_marker_and_dimensions() {
        let mut f = fixture();
        f.publish_codex(true);
        let view = f.codex.as_ref().unwrap();
        assert_eq!(view.toggles.len(), 1);
        let op = CodexAction::Toggle {
            row: 1,
            id: view.toggles[0].id.clone(),
        };
        assert!(view.permits(&op));
        assert_eq!(f.pointer_bytes(&op).unwrap(), b"\x1b[<0;3;2M\x1b[<0;3;2m");
        f.rows[1][0].0 = "  ▾ Worked for 2s".into();
        assert!(f.pointer_bytes(&op).is_none());
        f.rows[1][0].0 = "  ▸ Worked for 2s".into();
        f.cols -= 1;
        assert!(f.pointer_bytes(&op).is_none());
        f.cols += 1;
        f.rows[3][0].0 = "› 1. Yes, proceed".into();
        assert!(f.pointer_bytes(&op).is_none());
        f.publish_codex(true);
        assert!(!f.codex.unwrap().mouse);
    }
    #[test]
    fn never_point_at_a_shell_clipped_grid_cursor_or_menu() {
        for label in [
            "› /model",
            "  Keyboard shortcuts",
            "Enter to confirm",
            "› 2. Wait",
            "是否允许",
        ] {
            let mut f = fixture();
            f.rows[0][0].0 = label.into();
            f.publish_codex(true);
            assert!(f.codex.unwrap().toggles.is_empty());
        }
        for which in 0..4 {
            let mut f = fixture();
            f.clipped = which == 0;
            f.alternate = which != 1;
            if which == 2 {
                f.rows[1][0].3 = 16;
            }
            f.publish_codex(which != 3);
            assert!(f.codex.unwrap().toggles.is_empty());
        }
    }
    #[test]
    fn paste_requires_a_live_composer_not_find_or_prompt_history() {
        let mut f = fixture();
        f.publish_codex(true);
        assert!(!f.codex.as_ref().unwrap().prompt);
        f.rows[3][0].3 = 16;
        f.publish_codex(true);
        let paste = CodexAction::Paste {
            text: "first\nsecond".into(),
            submit: true,
        };
        assert!(f.codex.as_ref().unwrap().permits(&paste));
        for line in [
            "Find:",
            "Browsing · ↵ rewind · esc",
            "Type to find · esc cancel",
            "› /model",
            "› 1. Yes, proceed",
        ] {
            f.rows[2][0].0 = line.into();
            f.publish_codex(true);
            let cx = f.codex.as_ref().unwrap();
            assert!(!cx.mouse && !cx.permits(&paste) && !cx.permits(&CodexAction::Slash));
        }
        f.rows[2][0].0 = String::new();
        f.rows[3][0].0 = "Search".into();
        assert!(!f.codex_prompt());
    }

    #[test]
    fn inline_prompt_can_have_unused_rows_below_the_cursor() {
        let mut f = fixture();
        f.alternate = false;
        f.rows[3][0].3 = 16;
        f.rows.resize_with(76, Vec::new);
        assert!(f.codex_prompt());
        f.rows[75] = vec![Run("other output".into(), -1, -1, 0)];
        assert!(!f.codex_prompt());
        f.rows[75].clear();
        f.history = 4;
        assert!(!f.codex_prompt());
        f.history = 0;
        f.rows[3][0].3 = 0;
        assert!(!f.codex_prompt());
        f.rows[3] = Vec::new();
        assert!(!f.codex_prompt());
    }

    #[test]
    fn latest_requires_the_actual_scroll_hint_on_the_alternate_screen() {
        let mut f = fixture();
        f.rows[3][0].3 = 16;
        f.rows[2][0].0 = "      ↓ Back to bottom · esc ".into();
        f.publish_codex(true);
        assert!(f.codex.as_ref().unwrap().permits(&CodexAction::Latest));
        assert!(!f.codex.as_ref().unwrap().prompt);
        let latest = Input::Codex {
            action: CodexAction::Latest,
        };
        let check = |frame: &Frame| {
            latest.check_view(
                Reply::Frame {
                    frame: frame.clone(),
                },
                true,
            )
        };
        assert!(check(&f).is_some());
        f.rows[1][0].0 = "Enter to confirm".into();
        assert!(check(&f).is_none());
        f.rows[1][0].0.clear();
        f.alternate = false;
        assert!(check(&f).is_none());
        f.alternate = true;
        f.rows[2][0].0.clear();
        assert!(check(&f).is_none());
    }

    #[test]
    fn wheels_are_bounded_and_do_not_use_client_coordinates() {
        let f = fixture();
        assert_eq!(
            f.pointer_bytes(&CodexAction::Scroll { lines: -2 }).unwrap(),
            b"\x1b[<64;37;2M\x1b[<64;37;2M"
        );
        assert_eq!(
            f.pointer_bytes(&CodexAction::Scroll { lines: 1 }).unwrap(),
            b"\x1b[<65;37;2M"
        );
        assert!(f
            .pointer_bytes(&CodexAction::Scroll { lines: 17 })
            .is_none());
    }
}
