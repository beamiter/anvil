//! Pure presentation policy shared by the native GTK views and their tests.
use std::cell::RefCell;

const MAX_ROWS: usize = 256;
const MAX_COLUMNS: usize = 2048;

// jterm_engine::terminal::primary_text_range counts both endpoints against
// its private MAX_ROWS limit. Keep one capture so soft wraps stay intact.
const CAPTURE_ROWS: usize = 128;

pub(crate) fn capture_start(cursor_row: i64) -> i64 {
    cursor_row.saturating_sub((CAPTURE_ROWS - 1) as i64).max(0)
}

// Keep at most one small capture per visible overlay. Compare the exact
// decoded text, not a hash or cursor position: a modal prompt can replace
// a row in place. A resize can also move that prompt out of the live rows.
const MAX_CACHED_BYTES: usize = 128 * 1024;

#[derive(Default)]
pub(crate) struct CaptureCache {
    previous: RefCell<Option<(String, usize)>>,
}

impl CaptureCache {
    pub fn clear(&self) {
        self.previous.take();
    }

    pub fn changed_rows(&self, text: String, visible_rows: usize) -> Option<(Vec<String>, bool)> {
        let mut previous = self.previous.borrow_mut();
        if previous
            .as_ref()
            .is_some_and(|(old, height)| *height == visible_rows && *old == text)
        {
            return None;
        }
        let rows = bounded_lines(&text);
        let dialog = visible_dialog(&rows, visible_rows);
        // Move the snapshot into the cache without allocating a second copy.
        // Oversized captures still render and invalidate the previous one.
        *previous = (text.capacity() <= MAX_CACHED_BYTES).then_some((text, visible_rows));
        Some((rows, dialog))
    }
}

fn bounded_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<_> = text
        .lines()
        .rev()
        .take(MAX_ROWS)
        .map(|line| {
            // A short byte length also bounds the scalar count. Copy once
            // instead of growing a new String character by character.
            if line.len() > MAX_COLUMNS {
                if let Some((end, _)) = line.char_indices().nth(MAX_COLUMNS) {
                    return line[..end].to_owned();
                }
            }
            line.to_owned()
        })
        .collect();
    lines.reverse();
    lines
}

fn prompt_body(line: &str) -> Option<&str> {
    let body = line.trim_start().strip_prefix(['›', '❯'])?;
    (body.is_empty() || body.starts_with(' ')).then(|| body.trim_start())
}

fn is_response(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("• ") || line.starts_with("◦ ") || line.starts_with("● ")
}

/// A cursor can sit on tool output, a reply, or an indented continuation.
/// Only move rows into the draft when we can trace them back to a prompt.
pub(crate) fn split_input(mut lines: Vec<String>) -> (Vec<String>, String) {
    let clipped = lines.len() >= CAPTURE_ROWS;
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let mut input = String::new();
    for index in (0..lines.len()).rev() {
        let line = &lines[index];
        if prompt_body(line).is_some() {
            input = lines[index..].join("\n");
            lines.truncate(index);
            break;
        }
        if is_response(line) || (!line.starts_with("  ") && !line.trim().is_empty()) {
            break;
        }
    }
    // A full window can start in an indented answer whose heading scrolled
    // away. Still discard shell greetings and launch banners in long sessions.
    if let Some(first) = lines
        .iter()
        .position(|line| prompt_body(line).is_some() || is_response(line))
    {
        let continuation = clipped
            && lines[..first]
                .iter()
                .all(|line| line.starts_with("  ") || line.trim().is_empty());
        if !continuation {
            lines.drain(..first);
        }
    }
    (lines, input)
}

/// A numbered menu can leave the cursor above the confirmation footer.
pub(crate) fn interactive_prompt(input: &str) -> bool {
    let Some(body) = prompt_body(input) else {
        return false;
    };
    let rest = body.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.len() < body.len() && (rest.starts_with(". ") || rest.starts_with('、'))
}

/// Esc dismisses the popup but leaves the draft intact. Check the adjacent
/// menu above the cursor, including wrapped descriptions and clipped footers.
fn completion_open(live: &[String]) -> bool {
    let Some((cursor, above)) = live.split_last() else {
        return false;
    };
    let slash = prompt_body(cursor).is_some_and(|body| body.starts_with('/'));
    let mention = cursor.contains('@');
    if !slash && !mention {
        return false;
    }
    above
        .iter()
        .rev()
        .map(|row| row.trim())
        .skip_while(|row| row.is_empty())
        .take_while(|row| !row.is_empty())
        .any(|row| {
            if mention
                && (row.starts_with("enter/tab insert")
                    || row.strip_suffix('…').is_some_and(|prefix| {
                        prefix.len() >= 5 && "enter/tab insert · esc close".starts_with(prefix)
                    }))
            {
                return true;
            }
            // Short panes can omit the footer. A single filtered command
            // still has a selected row even when its description wraps.
            prompt_body(row).is_some_and(|option| {
                (slash && option.starts_with('/') && option.contains(' '))
                    || (mention && option.contains("  "))
            })
        })
}

// Check only the leading ASCII words. A terminal row can contain a long
// CJK command after the question, or a multibyte scalar across the cut.
fn strip_ascii_prefix<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, rest) = line.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

/// The shared projection checks the latest 18 rows. A long command can put
/// its question higher on screen. Check only the live rows up to the cursor,
/// before trimming the shell banner or separating a multi-line draft.
fn visible_dialog(rows: &[String], visible_rows: usize) -> bool {
    let live = &rows[rows.len().saturating_sub(visible_rows)..];
    if completion_open(live) {
        return true;
    }
    let mut tail = live
        .iter()
        .rev()
        .map(|row| row.trim())
        .filter(|row| !row.is_empty())
        .peekable();
    if let Some(row) = tail.peek() {
        let footer = row.to_ascii_lowercase();
        if footer.starts_with("reverse-i-search:")
            || footer.starts_with("failing reverse-i-search:")
            || (footer.starts_with("enter select") && footer.contains("esc "))
        {
            return true;
        }
    }
    tail.any(|line| {
        let question = line.trim_start_matches(['│', '┃']).trim_start();
        if question.starts_with("是否允许")
            || question.starts_with("是否要运行")
            || question.starts_with("需要批准")
            || question.starts_with("确认执行")
        {
            return true;
        }
        ["would you like to ", "do you want to "]
            .iter()
            .find_map(|prefix| strip_ascii_prefix(question, prefix))
            .is_some_and(|action| {
                ["run ", "allow ", "apply ", "proceed", "edit "]
                    .iter()
                    .any(|verb| strip_ascii_prefix(action, verb).is_some())
            })
    })
}

pub(crate) fn show_summary(groups: usize, blocked: bool, raw: bool) -> bool {
    groups > 0 && !blocked && !raw
}
pub(crate) fn can_send(ready: bool, running: bool, approval: bool) -> bool {
    ready && !running && !approval
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identical_captures_skip_projection_until_input_or_viewport_changes() {
        let cache = CaptureCache::default();
        let capture = "• Ran ls\n是否允许此操作？\n  details\n› next";
        assert!(cache.changed_rows(capture.into(), 3).unwrap().1);
        assert!(cache.changed_rows(capture.into(), 3).is_none());
        assert!(!cache.changed_rows(capture.into(), 2).unwrap().1);
        assert!(cache.changed_rows(capture.into(), 2).is_none());
        let edited = capture.replace("next", "edit");
        assert!(cache.changed_rows(edited.clone(), 2).is_some());
        assert!(cache.changed_rows(edited.clone(), 2).is_none());
        cache.clear();
        assert!(cache.changed_rows(edited, 2).is_some());

        // An in-place edit can change the dialog without changing its length.
        let normal = capture.replace("是否允许", "即将执行");
        assert!(!cache.changed_rows(normal, 3).unwrap().1);
        assert!(cache.changed_rows(capture.into(), 3).unwrap().1);
    }

    #[test]
    fn oversized_captures_render_but_are_never_retained() {
        let cache = CaptureCache::default();
        assert!(cache.changed_rows("› hi".into(), 1).is_some());
        for _ in 0..2 {
            let (rows, _) = cache
                .changed_rows("a".repeat(MAX_CACHED_BYTES + 1), 1)
                .unwrap();
            assert_eq!(rows, ["a".repeat(MAX_COLUMNS)]);
        }
        assert!(cache.changed_rows("› hi".into(), 1).is_some());
    }

    #[test]
    fn capture_limit_counts_scalars_not_utf8_bytes() {
        let row = format!("{}🌍", "界".repeat(MAX_COLUMNS - 1));
        assert_eq!(
            bounded_lines(&format!("{row}尾\r\n{row}")),
            [row.clone(), row]
        );
    }

    #[test]
    fn approvals_and_raw_choice_leave_original_terminal_visible() {
        assert!(show_summary(1, false, false));
        assert!(!show_summary(1, true, false));
        assert!(!show_summary(1, false, true));
        assert!(!show_summary(0, false, false));
    }
    #[test]
    fn prompt_is_not_an_assistant_message() {
        let (lines, tail) = split_input(bounded_lines(
            "welcome\n$ codex\n› inspect\n• Ran ls\n  └ ok\n› next",
        ));
        assert_eq!(lines, ["› inspect", "• Ran ls", "  └ ok"]);
        assert_eq!(tail, "› next");
        let (rows, _) = split_input(bounded_lines("• Earlier answer\n› more\n› next"));
        assert_eq!(rows, ["• Earlier answer", "› more"]);
    }

    #[test]
    fn commands_details_and_final_answers_stay_in_the_transcript() {
        for output in [
            "• Ran cargo test",
            "◦ 正在运行 cargo test",
            "● 已运行 ls\n  └ 完成",
            "• Ran ls\n• All done\n  测试通过",
            "• 已运行 ls\n• 完成",
        ] {
            let text = format!("› 检查\n{output}");
            let (rows, input) = split_input(bounded_lines(&text));
            assert_eq!(rows.join("\n"), text);
            assert!(input.is_empty());
        }
    }

    #[test]
    fn indented_drafts_are_not_sent_questions_or_activity() {
        for prompt in ["›", "❯"] {
            let draft = format!("{prompt} 检查界面\n  include English\n\n  保留空行");
            let text = format!("welcome\n› first\n• 已运行 ls\n{draft}\n  ");
            let (rows, input) = split_input(bounded_lines(&text));
            assert_eq!(rows, ["› first", "• 已运行 ls"]);
            assert_eq!(input, draft);
            let (rows, input) = split_input(bounded_lines(&format!("• Ran ls\n{prompt}")));
            assert_eq!(rows, ["• Ran ls"]);
            assert_eq!(input, prompt);
        }
    }

    #[test]
    fn numbered_menu_yields_without_a_visible_confirmation_footer() {
        for menu in [
            "› 1. Reset usage",
            "› 1. Reset usage\n  2. Add Credits\n  3. Continue with Luna Reserve",
            "❯ 2. 允许本次操作",
            "› 3、拒绝",
        ] {
            let (rows, input) = split_input(bounded_lines(&format!("• Ran ls\n{menu}")));
            assert_eq!(rows, ["• Ran ls"]);
            assert!(interactive_prompt(&input), "{menu}");
        }
        for draft in ["› 1.25", "› 继续", "❯ . cargo", "• 1. 前一项"] {
            assert!(!interactive_prompt(draft), "{draft}");
        }
    }

    #[test]
    fn slash_completion_stays_in_the_terminal_after_long_output() {
        let history = "  previous output\n".repeat(48);
        for command in [
            "› /",
            "› /mod",
            "❯ /model",
            "› /review choose a commit",
            "› /prompts:review",
        ] {
            let text = format!(
                "• Answer\n{history}─ Worked for 1s ─\n› /model    choose model\n  /vim    toggle Vim mode\n\n{command}"
            );
            assert!(visible_dialog(&bounded_lines(&text), 36), "{command}");
            let closed = bounded_lines(&format!("• Ran ls\n\n{command}"));
            assert!(!visible_dialog(&closed, 36));
            assert!(!interactive_prompt(command));
        }
        for menu in [
            "› /model  choose model",
            "› /permis… choose\n           mode",
        ] {
            let rows = bounded_lines(&format!("• Ran ls\n{menu}\n\n› /mo"));
            assert!(visible_dialog(&rows, 10));
            assert!(!visible_dialog(&rows, 2));
        }
        for draft in ["› /tmp/src/lib.rs", "› 查看 /model", "› explain /help"] {
            assert!(!interactive_prompt(draft), "{draft}");
        }
    }

    #[test]
    fn mentions_yield_only_while_the_popup_is_present() {
        for popup in [
            "  enter/tab insert · esc close · ↑/↓ select · ←/→ filter",
            "  enter/tab insert · esc clos…",
            "  enter/tab in…",
            "› OpenAI Docs  Codex and ChatG…  Skill",
        ] {
            for draft in ["› @", "› check @", "› @Docs"] {
                let open = bounded_lines(&format!("• Ran ls\n{popup}\n\n{draft}"));
                assert!(visible_dialog(&open, 8), "{popup}");
                assert!(!visible_dialog(&open, 2));
                let closed = bounded_lines(&format!("• Ran ls\n\n{draft}"));
                assert!(!visible_dialog(&closed, 8));
                assert!(!interactive_prompt(draft));
            }
        }
    }

    #[test]
    fn long_approvals_yield_until_the_question_leaves_the_live_screen() {
        for question in [
            "是否允许以下命令？",
            "│ Would you like to run the following command?",
            "┃ DO YOU WANT TO ApPlY 这些修改？",
        ] {
            let text = format!(
                "• Ran ls\n{question}\n{}› next",
                "  command details\n".repeat(34)
            );
            let lines = bounded_lines(&text);
            assert!(visible_dialog(&lines, 40));
            assert!(!visible_dialog(&lines, 35));
        }
        assert!(!visible_dialog(
            &bounded_lines("A 普通输出里出现中文和 emoji 🌏\n› next"),
            40
        ));
        assert!(!visible_dialog(
            &bounded_lines("• Would you like to run the example?\n› next"),
            40
        ));
    }

    #[test]
    fn model_picker_and_reverse_history_keep_their_live_footer() {
        for footer in [
            "  enter select · esc back  ",
            "  reverse-i-search: old question",
        ] {
            let lines = bounded_lines(&format!("• Ran ls\n› 1. First\n  2. Second\n↓\n{footer}"));
            assert!(visible_dialog(&lines, 36));
            let mut closed = lines;
            closed.push("› next".into());
            assert!(!visible_dialog(&closed, 36));
        }
    }

    #[test]
    fn full_window_keeps_leading_answer_continuations() {
        let text = format!("{}• Ran ls\n› next", "  prior answer\n".repeat(MAX_ROWS));
        let (rows, input) = split_input(bounded_lines(&text));
        assert_eq!(rows.len(), MAX_ROWS - 1);
        assert_eq!(rows[0], "  prior answer");
        assert_eq!(rows.last().unwrap(), "• Ran ls");
        assert_eq!(input, "› next");

        let text = format!(
            "{}$ codex\n› inspect\n• Ran ls\n› next",
            "old shell output\n".repeat(MAX_ROWS)
        );
        let (rows, _) = split_input(bounded_lines(&text));
        assert_eq!(rows, ["› inspect", "• Ran ls"]);
    }

    #[test]
    fn short_sessions_start_at_retained_row_zero() {
        assert_eq!(capture_start(7), 0);
        assert_eq!(capture_start(127), 0);
        assert_eq!(capture_start(128), 1);
        assert_eq!(capture_start(300), 173);
    }

    #[test]
    fn capture_is_bounded_preserves_unicode_and_recent_order() {
        let text = (0..300)
            .map(|i| format!("{i} {}", "界".repeat(3000)))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = bounded_lines(&text);
        assert_eq!(lines.len(), 256);
        assert!(lines[0].starts_with("44 "));
        assert!(lines[255].starts_with("299 "));
        assert!(lines.iter().all(|line| line.chars().count() <= 2048));
        assert!(lines.iter().all(|line| line.ends_with('界')));
    }
    #[test]
    fn messages_wait_for_handshake_idle_and_approval_resolution() {
        assert!(can_send(true, false, false));
        assert!(!can_send(false, false, false));
        assert!(!can_send(true, true, false));
        assert!(!can_send(true, false, true));
    }
}
