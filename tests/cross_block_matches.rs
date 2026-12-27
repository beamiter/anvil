//! Exercise the production scanner without a display or the VTE oracle.
use jterm_core::{cross_block_matches, prepared_search};

use cross_block_matches::activation;

#[test]
fn adjacent_hits_share_paint_but_keep_individual_utf8_jump_targets() {
    let expression = regex::Regex::new("界").unwrap();
    let text = "界界/界界\r\n界界";
    let ranges = [0..3, 3..6, 7..10, 10..13, 15..18, 18..21];
    for (ordinal, expected) in ranges.into_iter().enumerate() {
        let hit = activation(&expression, text, false, ordinal, 5).unwrap();
        assert_eq!(hit.selected, expected);
        assert_eq!(hit.highlights, vec![0..6, 7..13, 15..18]);
    }
    assert!(activation(&expression, text, false, 6, 5).is_none());
}

#[test]
fn dense_hits_respect_the_original_paint_budget_and_allow_later_jumps() {
    let expression = regex::Regex::new("界").unwrap();
    let text = "界".repeat(10_001);
    let hit = activation(&expression, &text, false, 10_000, 10_000).unwrap();
    assert_eq!(hit.selected, 30_000..30_003);
    assert_eq!(hit.highlights.len(), 1);
    assert_eq!(hit.highlights[0], 0..30_000);
    let unpainted = activation(&expression, &text, false, 1, 0).unwrap();
    assert_eq!(unpainted.selected, 3..6);
    assert!(unpainted.highlights.is_empty());
}

use cross_block_matches::line_hit;
use prepared_search::{PatternOptions, PreparedSearch};

#[test]
fn output_windows_match_individual_lines_at_every_kind_of_boundary() {
    use cross_block_matches::{lines_from, OutputSearch};

    let text = format!(
        "{}Key ſuccess\r\n\n{}kEy KEY\n.[]+\\x\n{}\n𐐀\r\nend",
        "x\n".repeat(2047),
        "界🙂\r\n".repeat(637),
        "Key".repeat(4096),
    );
    for (query, regex, whole_word) in [
        ("key", false, false),
        ("success", false, false),
        ("𐐨", false, false),
        (r".[]+\x", false, false),
        ("🙂\r\n界", false, false),
        ("key", false, true),
        (r"\Akey|^$|end\z", true, false),
        (r"(?i:key)|\b", true, true),
        ("", true, false),
    ] {
        for case_sensitive in [true, false] {
            let options = PatternOptions {
                regex,
                whole_word,
                case_sensitive,
            };
            let mut prepared = PreparedSearch::default();
            let re = prepared.prepare(query, options, 2 * 1024 * 1024).unwrap();
            for (start, budget) in [(0, 4096), (5, 257), (2046, 8192), (2240, 1024)] {
                let mut scan = OutputSearch::new(&text, re, whole_word);
                for (index, line) in lines_from(&text, start) {
                    assert_eq!(
                        scan.hit(line, budget),
                        line_hit(re, line, whole_word),
                        "{query:?} {options:?} row {index}, resume {start}, remaining {budget}"
                    );
                }
            }
        }
    }
}

fn whole_word(query: &str, regex: bool) -> prepared_search::CompiledPattern {
    PreparedSearch::default()
        .prepare(
            query,
            PatternOptions {
                regex,
                whole_word: true,
                case_sensitive: false,
            },
            2 * 1024 * 1024,
        )
        .unwrap()
        .clone()
}

#[test]
fn rejected_prefix_does_not_hide_an_overlapping_path_or_change_jump_order() {
    let re = whole_word("目录/目录", false);
    let line = "旧目录/目录/目录 目录/目录";
    let text = format!("{line}\r\n目录/目录");
    assert_eq!(line_hit(&re, line, true), Some((line.into(), 2)));
    let first = activation(&re, &text, true, 0, 1).unwrap();
    assert_eq!(first.selected, 10..23);
    assert_eq!(first.highlights, vec![first.selected]);
    let last = activation(&re, &text, true, 2, 1).unwrap();
    assert_eq!(last.selected, line.len() + 2..text.len());
    assert!(activation(&re, &text, true, 3, 1).is_none());
}

#[test]
fn whole_word_regex_can_retry_a_longer_branch_without_swallowing_punctuation() {
    let re = whole_word("foo|foobar", true);
    let text = "FOOBAR,foo;Xfoo foo_1";
    let second = activation(&re, text, true, 1, 8).unwrap();
    assert_eq!(second.selected, 7..10);
    assert_eq!(second.highlights, vec![0..6, 7..10]);
    let literal = whole_word("foo.foo", false);
    assert_eq!(
        activation(&literal, "xfoo.foo.foo", true, 0, 2)
            .unwrap()
            .selected,
        5..12
    );
    assert!(line_hit(&literal, "fooXfoo", true).is_none());
}

#[test]
fn whole_word_respects_combining_marks_and_regex_syntax() {
    let re = whole_word("e", false);
    assert!(line_hit(&re, "e\u{301} e² e_ e号", true).is_none());
    let re = whole_word("(?x)foo | foobar # comment", true);
    assert!(prepared_search::LinePattern::fast(&re).is_match("foobar"));
    let options = PatternOptions {
        regex: true,
        whole_word: true,
        ..Default::default()
    };
    let mut cache = PreparedSearch::default();
    assert!(cache
        .prepare("foo)|(?:bar", options, 2 * 1024 * 1024)
        .is_err());
}

#[test]
fn numeric_neighbours_do_not_mask_later_overlapping_literals() {
    let expression = whole_word("foo.foo", false);
    for number in ["²", "¾", "①", "𝋀"] {
        let line = format!("{number}foo.foo.foo foo.foo");
        assert_eq!(line_hit(&expression, &line, true), Some((line.clone(), 2)));
        let document = format!("{line}\r\nfoo.foo");
        let first = activation(&expression, &document, true, 0, 1).unwrap();
        assert_eq!(first.selected, number.len() + 4..number.len() + 11);
        let third = activation(&expression, &document, true, 2, 1).unwrap();
        assert_eq!(third.selected, line.len() + 2..document.len());
        assert_eq!(first.highlights, third.highlights);
    }
}

#[test]
fn numeric_suffix_retries_a_longer_branch_and_reuses_delimiters() {
    let expression = whole_word("foo|foo²|foo¾", true);
    let line = "foo,FOO²,foo¾ foo Xfoo²";
    let hit = activation(&expression, line, true, 2, 8).unwrap();
    assert_eq!(hit.highlights, vec![0..3, 4..9, 10..15, 16..19]);
    assert_eq!(&line[hit.selected], "foo¾");
    assert_eq!(line_hit(&expression, line, true).unwrap().1, 4);
}

#[test]
fn numeric_recovery_keeps_anchors_punctuation_and_empty_match_progress() {
    let expression = whole_word(r"\A!|!|!²", true);
    let hit = activation(&expression, "!!²", true, 1, 4).unwrap();
    assert_eq!(hit.selected, 1..4);
    let anchored = whole_word(r"\A!|!|\A!²", true);
    assert!(activation(&anchored, "!!²", true, 1, 4).is_none());
    let empty = whole_word(r"(?:|²)", true);
    let hit = activation(&empty, "² ²", true, 1, 10).unwrap();
    assert_eq!(hit.highlights, vec![0..2, 3..5]);
    assert_eq!(hit.selected, 3..5);
    assert!(activation(&empty, "² ²", true, 2, 10).is_none());
}

#[test]
fn repeated_ascii_words_preserve_case_boundaries_and_overlapping_starts() {
    use cross_block_matches::line_matches;
    use prepared_search::LinePattern;
    for (query, regex, line) in [
        ("foo", true, "foo Foo _foo foo_ foo2 2foo fOO foo"),
        (
            "foo.foo",
            false,
            "foo.foo xfoo.foo.foo FOO.FOO fooXfoo foo.fo",
        ),
        ("++", false, "++ +++++ ++x x+++ +"),
        ("K", true, "K k K K² k\u{301} K"),
        ("s", true, "s s ſ xS S"),
        ("", false, " ! # !!"),
        ("f.o", true, "foo Foo f.o f0o"),
        ("(?i)foo", true, "foo Foo FOO foo"),
    ] {
        for case_sensitive in [true, false] {
            let mut cache = PreparedSearch::default();
            let re = cache
                .prepare(
                    query,
                    PatternOptions {
                        regex,
                        whole_word: true,
                        case_sensitive,
                    },
                    2 * 1024 * 1024,
                )
                .unwrap();
            let expected = line_matches(re.fast(), line, true).collect::<Vec<_>>();
            assert_eq!(
                line_matches(re, line, true).collect::<Vec<_>>(),
                expected,
                "{query:?}, {line:?}, case_sensitive={case_sensitive}"
            );
        }
    }
}

#[test]
fn repeated_ascii_jumps_keep_crlf_offsets_and_original_paint_budget() {
    let re = whole_word("foo.foo", false);
    let text = "foo.foo xfoo.foo.foo FOO.FOO\r\nfoo.foo foo.foo";
    let last = activation(&re, text, true, 4, 2).unwrap();
    assert_eq!(last.highlights, vec![0..7, 13..20]);
    assert_eq!(last.selected, text.len() - 7..text.len());
    assert!(activation(&re, text, true, 5, 2).is_none());
}

#[test]
fn repeated_unicode_words_agree_with_the_full_boundary_expression() {
    use cross_block_matches::line_matches;

    for (word, line) in [
        (
            "错误",
            "错误 （错误） 超错误 错误号 错误_ 错误² 错误¾ 错误🙂",
        ),
        ("目录/目录", "目录/目录 旧目录/目录/目录 ²目录/目录/目录"),
        ("e", "e e\u{301} \u{200d}e e\u{200c} e‿ e² e ①e e"),
        ("K", "K k K K² K Kx K"),
        ("K", "K k K k"),
        ("ſ", "s S s S"),
        ("Σ", "Σ ς σ Σ"),
        ("🙂/🙂", "🙂/🙂 ²🙂/🙂/🙂 🙂/🙂"),
        ("++", "++ +++ x+++ 中文++ ++🙂"),
    ] {
        // A noncapturing group forces the general regex path, including
        // retries after a superscript or fraction rejected an earlier start.
        let grouped = format!("(?:{})", regex::escape(word));
        for case_sensitive in [false, true] {
            let ranges = |query: &str, regex| {
                let mut cache = PreparedSearch::default();
                let re = cache
                    .prepare(
                        query,
                        PatternOptions {
                            regex,
                            whole_word: true,
                            case_sensitive,
                        },
                        2 * 1024 * 1024,
                    )
                    .unwrap();
                line_matches(re, line, true).collect::<Vec<_>>()
            };
            let expected = ranges(&grouped, true);
            assert_eq!(ranges(word, false), expected, "{word:?}, {line:?}");
            if !word.chars().any(regex_syntax::is_meta_character) {
                assert_eq!(ranges(word, true), expected, "{word:?}, {line:?}");
            }
        }
    }
}

#[test]
fn dense_unicode_words_preserve_jump_offsets_beyond_the_paint_limit() {
    let re = whole_word("错误", false);
    let line = format!("{}（错误） 错误² 超错误", "错误 ".repeat(12_000));
    let text = format!("{line}\r\n错误");
    assert_eq!(line_hit(&re, &line, true).unwrap().1, 12_001);
    let hit = activation(&re, &text, true, 12_001, 3).unwrap();
    assert_eq!(hit.highlights, vec![0..6, 7..13, 14..20]);
    assert_eq!(hit.selected, line.len() + 2..text.len());
    assert!(activation(&re, &text, true, 12_002, 3).is_none());
}

#[test]
fn direct_regex_counts_keep_the_next_lines_first_jump_ordinal() {
    for (pattern, line) in [
        (r"^|$", "界🙂"),
        (r"界*|a", "界界a🙂界"),
        (r"\b", "e\u{301} 中文"),
        (r"(?i)k|s", "KKk ſs"),
        (r"(?P<word>错误|警告)+", "错误警告 错误"),
    ] {
        let re = regex::Regex::new(pattern).unwrap();
        let spans = re.find_iter(line).map(|m| m.range()).collect::<Vec<_>>();
        let count = line_hit(&re, line, false).unwrap().1;
        assert_eq!(count, spans.len(), "{pattern:?}");
        let text = format!("{line}\r\n{line}");
        let next = activation(&re, &text, false, count, 1).unwrap();
        let base = line.len() + 2;
        assert_eq!(next.selected, base + spans[0].start..base + spans[0].end);
    }
}

#[test]
fn resuming_lines_matches_str_lines_across_split_scalars_and_crlf() {
    use cross_block_matches::lines_from;
    for text in [
        String::new(),
        "\r\n\n尾行\r".to_owned(),
        format!("{}🙂\r\n第二行\n", "a".repeat(4095)),
        format!("{}\r\n第二行\r\n", "a".repeat(4095)),
        format!("{}终点", "\n".repeat(12_000)),
        "甲\n乙\r\n🙂\n".repeat(4096),
    ] {
        let rows: Vec<_> = text.lines().enumerate().collect();
        for start in [0, 1, 2, 511, 4095, 4096, 4097, 8192, rows.len(), usize::MAX] {
            assert_eq!(
                lines_from(&text, start).collect::<Vec<_>>(),
                rows.get(start..).unwrap_or_default(),
                "resuming at {start} of {} rows",
                rows.len()
            );
        }
    }
}

#[test]
fn dense_resume_seeks_the_exact_source_row_at_every_break() {
    use cross_block_matches::lines_from;

    // Include empty halves, UTF-8 scalars and CRLF split at a midpoint,
    // then move the same bytes around without changing the total length.
    let sparse = "x".repeat(2047);
    let dense = "\n".repeat(4095);
    let mixed = "甲\n\r\n🙂\n".repeat(127);
    for text in [
        format!("{sparse}🙂\n{dense}\r\n{mixed}tail\r"),
        format!("{dense}\r\n{mixed}{sparse}🙂\ntail\r"),
    ] {
        for (index, expected) in text.lines().enumerate() {
            let (row, actual) = lines_from(&text, index).next().unwrap();
            assert_eq!((row, actual), (index, expected));
            // Equal text alone cannot distinguish adjacent blank rows.
            assert!(
                std::ptr::eq(actual, expected),
                "wrong offset for row {index}"
            );
        }
        assert!(lines_from(&text, text.lines().count()).next().is_none());
    }
}
