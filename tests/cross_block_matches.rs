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
