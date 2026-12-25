//! Read-only changes by confirmed question. The caller supplies the same
//! lexical path checks and path budget as its conversation file index.
use jterm_core::review_input::safe_inline_display;
use std::collections::HashSet;

pub(super) struct Row<'a> {
    pub id: u64,
    pub kind: &'a str,
    pub item_type: &'a str,
    pub text: &'a str,
    pub paths: &'a [String],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Timeline(Vec<Turn>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Turn {
    number: usize,
    question_id: u64,
    preview: String,
    search: String,
    files: Vec<(String, u64)>,
}

pub(super) struct Group<'a> {
    pub number: usize,
    pub question_id: u64,
    pub preview: &'a str,
    pub total: usize,
    pub matches: usize,
    pub files: Vec<(&'a str, u64)>,
}

pub(super) struct Page<'a> {
    pub index: usize,
    pub pages: usize,
    pub questions: usize,
    pub locations: usize,
    pub groups: Vec<Group<'a>>,
}

// A wrapped prompt is still searchable as one line. Keep the query for
// path matching separate: consecutive spaces there can be significant.
fn single_line(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    for word in input.split_whitespace() {
        if !result.is_empty() {
            result.push(' ');
        }
        result.push_str(word);
    }
    result
}

// A question number is a whole first word. After selecting a question,
// narrow by path even when the prompt itself names that file.
fn question_filter(query: &str) -> (Option<usize>, &str) {
    let (head, rest) = query.split_once(char::is_whitespace).unwrap_or((query, ""));
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if let Some(number) = head.strip_prefix('#').filter(|s| digits(s)) {
        // Overflow, like #0, can never select a loaded question.
        (Some(number.parse().unwrap_or(0)), rest.trim_start())
    } else if head.strip_prefix("##").is_some_and(digits) {
        (None, &query[1..])
    } else {
        (None, query)
    }
}

impl Timeline {
    // Limit native widgets by location, not by question. A large group
    // can continue on the next page with the same heading and counts.
    pub fn page(&self, query: &str, index: usize, limit: usize) -> Page<'_> {
        let mut groups = self.filter(query);
        let questions = groups.len();
        let locations: usize = groups.iter().map(|g| g.matches).sum();
        let limit = limit.max(1);
        let pages = locations.div_ceil(limit);
        let index = index.min(pages.saturating_sub(1));
        let mut skip = index * limit;
        let mut remaining = limit;
        groups.retain_mut(|group| {
            if remaining == 0 {
                return false;
            }
            if skip >= group.matches {
                skip -= group.matches;
                return false;
            }
            group.files.drain(..skip);
            skip = 0;
            group.files.truncate(remaining);
            remaining -= group.files.len();
            true
        });
        Page {
            index,
            pages,
            questions,
            locations,
            groups,
        }
    }

    pub fn collect<'a>(
        rows: impl DoubleEndedIterator<Item = Row<'a>>,
        mut resolve: impl FnMut(&str) -> Option<String>,
    ) -> Self {
        let mut turns = Vec::new();
        let mut count = 0;
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        // History can assign larger IDs to older messages. Walk backwards
        // to keep the last structured evidence for each path in each turn.
        for row in rows.rev().filter(|r| r.id != 0) {
            if row.kind == "user" {
                count += 1;
                if !files.is_empty() {
                    let question = single_line(row.text);
                    turns.push(Turn {
                        number: count,
                        question_id: row.id,
                        preview: if question.is_empty() {
                            "（无文字）".into()
                        } else {
                            safe_inline_display(&question, 144)
                        },
                        search: question.to_lowercase(),
                        files: std::mem::take(&mut files),
                    });
                    seen.clear();
                }
            } else if row.kind == "activity" && row.item_type == "fileChange" {
                // Match the core's per-record bound, even for a local fixture.
                for raw in row.paths.iter().take(24).rev() {
                    if let Some(path) = resolve(raw) {
                        if seen.insert(path.clone()) {
                            files.push((path, row.id));
                        }
                    }
                }
            }
        }
        // Count questions without changes too. A partial prefix without its
        // question has no trustworthy group and is deliberately left out.
        for turn in &mut turns {
            turn.number = count + 1 - turn.number;
        }
        Self(turns)
    }

    // Resolve the entire selection before pagination. Never fall back to a
    // whole-group draft when a filtered action has gone stale.
    pub fn review_draft(
        &self,
        question: u64,
        filter: Option<&str>,
        request: &str,
        draft: &str,
    ) -> Result<String, &'static str> {
        let group = self
            .filter(filter.unwrap_or_default())
            .into_iter()
            .find(|g| g.question_id == question && (filter.is_none() || g.matches < g.total))
            .ok_or("提问或筛选已更新，请重新选择。")?;
        let mut body = format!(
            "第 {} 问 · {} 个变更文件\n\n{request}\n",
            group.number, group.matches
        );
        for (path, _) in group.files {
            if path
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                return Err("路径包含控制字符，草稿未更改。");
            }
            // Do not let a path become a link, image, or another task.
            let ticks = path.split(|c| c != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(ticks + 1);
            let pad = if ticks == 0 { "" } else { " " };
            body.push_str(&format!("\n- {fence}{pad}{path}{pad}{fence}"));
            if body.len() > 128 * 1024 {
                return Err("审查请求超过 128 KiB，草稿未更改。");
            }
        }
        // A single empty line at either edge still bounds a paragraph.
        // In the middle, require a blank line so a longer list stays distinct.
        let draft = draft.replace("\r\n", "\n");
        if draft.match_indices(&body).any(|(at, _)| {
            let before = &draft[..at];
            let after = &draft[at + body.len()..];
            (matches!(before, "" | "\n") || before.ends_with("\n\n"))
                && (matches!(after, "" | "\n") || after.starts_with("\n\n"))
        }) {
            return Err("草稿中已有这组审查请求。");
        }
        Ok(body)
    }

    pub fn filter(&self, query: &str) -> Vec<Group<'_>> {
        let query = query.trim().to_lowercase();
        let (number, query) = question_filter(&query);
        let prompt = single_line(query);
        self.0
            .iter()
            .filter(|turn| number.is_none_or(|n| n == turn.number))
            .filter_map(|turn| {
                let all = query.is_empty() || (number.is_none() && turn.search.contains(&prompt));
                let files: Vec<_> = turn
                    .files
                    .iter()
                    .filter(|(path, _)| all || path.to_lowercase().contains(query))
                    .map(|(path, id)| (path.as_str(), *id))
                    .collect();
                (!files.is_empty()).then_some(Group {
                    number: turn.number,
                    question_id: turn.question_id,
                    preview: &turn.preview,
                    total: turn.files.len(),
                    matches: files.len(),
                    files,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: u64, text: &str) -> Row<'_> {
        Row {
            id,
            kind: "user",
            text,
            paths: &[],
            item_type: "userMessage",
        }
    }

    fn change(id: u64, paths: &[String]) -> Row<'_> {
        Row {
            id,
            kind: "activity",
            text: "",
            paths,
            item_type: "fileChange",
        }
    }

    #[test]
    fn keeps_each_questions_last_change_even_if_the_same_path_changes_again() {
        let paths = ["src/a.rs".into(), "src/b.rs".into(), "./src/a.rs".into()];
        let timeline = Timeline::collect(
            [
                change(100, &paths), // incomplete historical prefix
                question(98, "First\n step"),
                change(99, &paths),
                change(2, &paths[..1]),
                question(3, "No changes"),
                Row {
                    item_type: "activityGroup",
                    ..change(4, &paths)
                },
                Row {
                    kind: "assistant",
                    ..change(5, &paths)
                },
                question(6, "Last"),
                change(7, &paths[..1]),
                question(0, "local echo"),
                change(8, &paths[1..2]),
                change(0, &paths),
            ]
            .into_iter(),
            |p| Some(p.trim_start_matches("./").into()),
        );
        let groups = timeline.filter("");
        assert_eq!(groups.len(), 2);
        assert_eq!((groups[0].number, groups[0].question_id), (3, 6));
        assert_eq!(groups[0].files, [("src/b.rs", 8), ("src/a.rs", 7)]);
        assert_eq!((groups[1].number, groups[1].question_id), (1, 98));
        assert_eq!(groups[1].files, [("src/a.rs", 2), ("src/b.rs", 99)]);
        assert_eq!(groups[1].preview, "First step");
    }

    #[test]
    fn searches_beyond_the_safe_caption_and_filters_individual_paths() {
        let text = format!("\u{202e}修复\t{}\nLogin Flow", "界".repeat(100));
        let paths = [
            "src/Auth.rs".into(),
            "使用  说明.md".into(),
            "../skip".into(),
        ];
        let timeline =
            Timeline::collect([question(1, &text), change(2, &paths)].into_iter(), |p| {
                (!p.starts_with("..")).then(|| p.to_owned())
            });
        let group = &timeline.filter(" login FLOW ")[0];
        assert_eq!(group.files.len(), 2);
        assert!(group.preview.ends_with('…'));
        assert!(group.preview.len() <= 144);
        assert!(!group.preview.contains(['\u{202e}', '\n', '\t']));
        let filtered = &timeline.filter("auth")[0];
        assert_eq!(filtered.files, [("src/Auth.rs", 2)]);
        assert_eq!(filtered.total, 2);
        assert_eq!(
            timeline.filter("使用  说明")[0].files,
            [("使用  说明.md", 2)]
        );
        assert!(timeline.filter("使用 说明").is_empty());
        assert!(timeline.filter("skip").is_empty());
    }

    #[test]
    fn numbered_questions_are_exact_and_only_filter_paths_after_the_number() {
        let paths = ["src/a.rs".into(), "使用  说明.md".into()];
        let timeline = Timeline::collect(
            [
                question(95, "Issue #3 and #3rd"),
                change(96, &paths[..1]),
                question(97, "No changes"),
                question(1, "Check src/a.rs"),
                change(2, &paths),
            ]
            .into_iter(),
            |p| Some(p.into()),
        );
        assert_eq!(timeline.filter("#3")[0].files.len(), 2);
        assert_eq!(
            timeline.filter("  #03\t SRC/A.RS  ")[0].files,
            [("src/a.rs", 2)]
        );
        assert_eq!(
            timeline.filter("#3 使用  说明")[0].files,
            [("使用  说明.md", 2)]
        );
        assert_eq!(timeline.filter("##3")[0].question_id, 95);
        assert_eq!(timeline.filter("#3rd")[0].question_id, 95);
        for query in [
            "#3 使用 说明",
            "#3 check",
            "#0",
            "#2",
            "#33",
            "#9999999999999999999999",
        ] {
            assert!(timeline.filter(query).is_empty());
        }
    }

    #[test]
    fn review_matches_spans_pages_without_leaking_hidden_paths_or_query_text() {
        let paths = ["a.rs".into(), "private.md".into(), "b.rs".into()];
        let timeline = Timeline::collect(
            [question(10, "hidden"), change(11, &paths)].into_iter(),
            |p| Some(p.into()),
        );
        let query = "#1 .RS";
        let page = timeline.page(query, 1, 1);
        assert_eq!(page.groups[0].files, [("a.rs", 11)]);
        let review = |filter, draft| timeline.review_draft(10, Some(filter), "审查", draft);
        let body = review(query, "").unwrap();
        assert_eq!(body, "第 1 问 · 2 个变更文件\n\n审查\n\n- `b.rs`\n- `a.rs`");
        assert!(review(query, &body).is_err());
        assert_eq!(review(".rs", "").unwrap(), body);
        for stale in ["", "#1", "hidden", "none", "#2 .rs"] {
            assert!(review(stale, "").is_err());
        }
    }

    #[test]
    fn pages_by_location_and_keeps_original_numbers_after_filtering() {
        let paths = ["a.rs".into(), "b.md".into(), "c.rs".into(), "d.rs".into()];
        let timeline = Timeline::collect(
            [
                question(10, "one"),
                change(11, &paths),
                question(2, "two"),
                change(3, &paths[..1]),
            ]
            .into_iter(),
            |p| Some(p.into()),
        );
        let first = timeline.page(".rs", 0, 2);
        assert_eq!((first.locations, first.questions, first.pages), (4, 2, 2));
        assert_eq!(first.groups[0].number, 2);
        assert_eq!(first.groups[1].files, [("d.rs", 11)]);
        let last = timeline.page(".rs", usize::MAX, 2);
        assert_eq!(last.index, 1);
        assert_eq!(last.groups.len(), 1);
        let rest = &last.groups[0];
        assert_eq!((rest.number, rest.matches, rest.total), (1, 3, 4));
        assert_eq!(rest.files, [("c.rs", 11), ("a.rs", 11)]);
        let empty = timeline.page("absent", 20, 2);
        assert_eq!((empty.index, empty.pages, empty.locations), (0, 0, 0));
        assert!(empty.groups.is_empty());
    }

    #[test]
    fn ignores_unattributed_changes_and_limits_paths_before_resolution() {
        let paths: Vec<_> = (0..25).map(|i| format!("file{i}")).collect();
        let timeline = Timeline::collect([question(1, " "), change(2, &paths)].into_iter(), |p| {
            Some(p.into())
        });
        let group = &timeline.filter("")[0];
        assert_eq!(group.preview, "（无文字）");
        assert_eq!(group.total, 24);
        assert!(timeline.filter("file24").is_empty());
        let partial = Timeline::collect(
            [question(0, "pending"), change(2, &paths)].into_iter(),
            |p| Some(p.into()),
        );
        assert!(partial.filter("").is_empty());
    }

    #[test]
    fn review_uses_the_whole_turn_even_when_the_view_is_filtered_and_paged() {
        let paths = [
            "a.rs".into(),
            "tricky `name`.md".into(),
            "b.rs".into(),
            "a.rs".into(),
        ];
        let history = Timeline::collect(
            [
                question(90, "private text"),
                change(91, &paths),
                question(3, "later"),
                change(4, &["later.rs".into()]),
            ]
            .into_iter(),
            |p| Some(p.into()),
        );
        let selected = &history.page(".rs", 1, 1).groups[0];
        assert_eq!(selected.total, 3);
        let group = history
            .review_draft(selected.question_id, None, "请审查", "保留")
            .unwrap();
        assert_eq!(
            group,
            "第 1 问 · 3 个变更文件\n\n请审查\n\n- `a.rs`\n- `b.rs`\n- `` tricky `name`.md ``"
        );
        for draft in [
            format!("保留\n\n{group}\n\n后续"),
            format!("{group}\n"),
            format!("\n{group}"),
            format!("\n{group}\n").replace('\n', "\r\n"),
        ] {
            assert!(history.review_draft(90, None, "请审查", &draft).is_err());
        }
        assert!(history
            .review_draft(90, None, "请审查", &format!("{group}\n- `more.rs`"))
            .is_ok());
        assert!(history
            .review_draft(90, None, "请审查", &format!("{group} revised"))
            .is_ok());
        assert!(history.review_draft(999, None, "请审查", "").is_err());
    }

    #[test]
    fn review_never_returns_a_partial_block_for_unsafe_or_oversize_paths() {
        for path in [
            "a\n- extra".into(),
            "a\u{2028}extra".into(),
            "x".repeat(128 * 1024),
        ] {
            let paths = [path, "safe.rs".into()];
            let history =
                Timeline::collect([question(1, "q"), change(2, &paths)].into_iter(), |p| {
                    Some(p.into())
                });
            assert!(history.review_draft(1, None, "review", "").is_err());
        }
    }
}
