//! Exercise the production scanner without a display or the VTE oracle.
#[path = "../src/block_view/cross_block_matches.rs"]
mod cross_block_matches;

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

#[path = "../src/block_view/prepared_search.rs"]
mod prepared_search;
use cross_block_matches::line_hit;
use prepared_search::{PatternOptions, PreparedSearch};

fn whole_word(query: &str, regex: bool) -> regex::Regex {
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
    assert!(re.is_match("foobar"));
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
