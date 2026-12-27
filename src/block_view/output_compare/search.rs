//! Compare the exact runs named by search without activating either row.

use super::{
    matching_run_ids, previous_run_ids, show_records, BackendRecordRef, BlockState, TermView,
};
use crate::block_view::BackendRecords;
use relm4::gtk::prelude::Cast;
use std::collections::HashSet;

fn comparison_ids(
    records: &BackendRecords<'_>,
    current: u64,
    baseline: Option<u64>,
) -> Result<HashSet<u64>, &'static str> {
    // A pair of rows can represent two lines of the same block. Reject
    // that case before forming a set or attempting an automatic match.
    let ids = match baseline {
        Some(id) if id == current => {
            return Err("Choose two different blocks to compare their output.");
        }
        Some(id) => [id, current],
        None => match records {
            BackendRecords::Blocks(cards) => {
                matching_run_ids(cards.iter().map(BackendRecordRef::Block), current)?
            }
            BackendRecords::Metadata(store) => previous_run_ids(&store.records, current)?,
        },
    };
    // Capture validates both identities in session order, independent of
    // search ordering, numeric ID order, and which run was marked first.
    Ok(HashSet::from(ids))
}

impl TermView {
    pub(crate) fn compare_search_result(
        &self,
        current: u64,
        baseline: Option<u64>,
    ) -> Result<(), &'static str> {
        if self.fullscreen.get() || self.bstate.get() == BlockState::AltScreen {
            return Err("The full-screen application owns this terminal.");
        }
        let records = self.render_backend.records();
        let ids = comparison_ids(&records, current, baseline)?;
        show_records(self.root.upcast_ref(), records, &ids)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        capture_records,
        tests::{metadata_record, record},
        BACKGROUND_NOTICE,
    };
    use super::*;
    use crate::block_view::{BlockData, UnifiedZoneStore, ZoneOutputSnapshot};
    use std::{cell::RefCell, collections::VecDeque};

    fn outputs(
        records: &BackendRecords<'_>,
        current: u64,
        baseline: Option<u64>,
    ) -> Result<[String; 2], &'static str> {
        let ids = comparison_ids(records, current, baseline)?;
        Ok(capture_records(records, &ids)?.map(|run| run.output))
    }

    fn unified(cards: &VecDeque<BlockData>) -> RefCell<UnifiedZoneStore> {
        let mut store = UnifiedZoneStore::new();
        for card in cards {
            let mut run = metadata_record();
            run.id = card.id;
            run.is_background = card.is_background();
            // Unified's identity bit takes priority over stale command text.
            run.cmd = if run.is_background {
                "build".into()
            } else {
                card.cmd.clone()
            };
            run.cwd.clone_from(&card.cwd);
            store.records.push_back(run);
            store.insert_snapshot(
                card.id,
                ZoneOutputSnapshot {
                    plain: card.output.clone(),
                    truncated: false,
                },
            );
        }
        RefCell::new(store)
    }

    #[test]
    fn search_compares_the_selected_run_or_two_explicit_ids_in_session_order() {
        let mut other_folder = record(61, "build", "different folder");
        other_folder.cwd = Some("/workspace/Project".into());
        let cards = VecDeque::from([
            record(91, "build", "old"),
            record(30, "build", "previous"),
            other_folder,
            record(4, "build ", "different command"),
            record(5, "", "background"),
            record(2, "build", "chosen"),
            record(1, "build", "later"),
        ]);
        let store = unified(&cards);
        let cards = RefCell::new(cards);
        for records in [
            BackendRecords::Blocks(cards.borrow()),
            BackendRecords::Metadata(store.borrow()),
        ] {
            assert_eq!(outputs(&records, 2, None).unwrap(), ["previous", "chosen"]);
            for (current, baseline) in [(61, 4), (4, 61)] {
                assert_eq!(
                    outputs(&records, current, Some(baseline)).unwrap(),
                    ["different folder", "different command"]
                );
            }
            // Same-block rows must not fall back to the matching run.
            assert!(outputs(&records, 2, Some(2)).is_err());
            assert!(outputs(&records, 91, None).is_err());
            assert!(outputs(&records, 99, None).is_err());
            assert!(outputs(&records, 2, Some(99)).is_err());
            assert!(outputs(&records, 99, Some(2)).is_err());
            assert_eq!(outputs(&records, 5, None), Err(BACKGROUND_NOTICE));
            assert_eq!(outputs(&records, 2, Some(5)), Err(BACKGROUND_NOTICE));
        }

        // Evicting only the nearest run's output cannot substitute the
        // older snapshot, even though the command and folder also match.
        store.borrow_mut().remove_snapshot(30);
        let records = BackendRecords::Metadata(store.borrow());
        assert!(outputs(&records, 2, None).unwrap_err().contains("snapshot"));
        assert_eq!(outputs(&records, 2, Some(91)).unwrap(), ["old", "chosen"]);
    }

    #[test]
    fn search_rejects_a_duplicate_id_before_the_nearest_matching_pair() {
        let cards = VecDeque::from([
            record(30, "other", "duplicate"),
            record(30, "build", "previous"),
            record(2, "build", "chosen"),
        ]);
        let store = unified(&cards);
        let cards = RefCell::new(cards);
        for records in [
            BackendRecords::Blocks(cards.borrow()),
            BackendRecords::Metadata(store.borrow()),
        ] {
            for baseline in [None, Some(30)] {
                assert!(outputs(&records, 2, baseline)
                    .unwrap_err()
                    .contains("unique"));
            }
        }
    }
}
