//! Following where a source's rows are, from a log position.

use spool::core::{Actor, Op, Seq};
use spool::{Error, RowPlacementPage, RowState};
use spool_testing::*;

use super::populated;

fn person() -> Actor {
    Actor::User("reviewer".into())
}

/// Each `key: state` of a page, in its order.
fn states(page: &RowPlacementPage) -> Vec<(String, RowState)> {
    page.placements
        .iter()
        .map(|placed| (placed.key.clone(), placed.state))
        .collect()
}

#[test]
fn a_source_follows_its_rows_through_matches_merges_splits_and_retractions() {
    let engine = populated();
    let first = engine.placements("shop", Seq::ZERO, 100).unwrap();
    assert_eq!(first.through, first.head);
    assert_eq!(
        states(&first),
        [
            ("1".into(), RowState::Placed),
            ("2".into(), RowState::Placed),
            ("3".into(), RowState::Placed),
        ]
    );
    assert_eq!(first.placements[0].identity, identity(&engine, "shop", "1"));
    assert_eq!(first.placements[0].record, record_id(&engine, "shop", "1"));
    // The depot's row matched both and waits for review: no changeset has
    // placed it, but a source reading from the start learns of it once one
    // does.
    let depot = engine.placements("depot", Seq::ZERO, 100).unwrap();
    assert!(depot.placements.is_empty());

    // Nothing has changed since.
    let seen = first.through;
    assert!(
        engine
            .placements("shop", seen, 100)
            .unwrap()
            .placements
            .is_empty()
    );

    // A merge moves the hammer to the anvils, and only it.
    let (anvils, hammer) = (
        identity(&engine, "shop", "1").unwrap(),
        identity(&engine, "shop", "3").unwrap(),
    );
    engine
        .author(
            person(),
            None,
            vec![Op::Merge {
                from: hammer,
                into: anvils,
            }],
        )
        .unwrap();
    let merged = engine.placements("shop", seen, 100).unwrap();
    assert_eq!(states(&merged), [("3".into(), RowState::Placed)]);
    assert_eq!(merged.placements[0].identity, Some(anvils));
    assert_eq!(merged.placements[0].changed, seen.next());

    // A split takes the hammer out again, and a retraction takes back an
    // anvil.
    let seen = merged.through;
    engine
        .split(
            anvils,
            &[record_id(&engine, "shop", "3")],
            true,
            None,
            person(),
            None,
        )
        .unwrap();
    engine
        .retract("shop", "thing", &["2".into()], person(), None)
        .unwrap();
    let changed = engine.placements("shop", seen, 100).unwrap();
    assert_eq!(
        states(&changed),
        [
            ("3".into(), RowState::Placed),
            ("2".into(), RowState::Retracted),
        ]
    );
    assert_ne!(changed.placements[0].identity, Some(anvils));
    assert_eq!(changed.placements[1].identity, None);
}

#[test]
fn a_page_of_placements_ends_between_changesets() {
    let engine = populated();
    // The first match placed rows 1, 2 and 3 in one changeset: a page of
    // one gives that changeset whole.
    let page = engine.placements("shop", Seq::ZERO, 1).unwrap();
    assert_eq!(page.placements.len(), 3);
    let first = page.placements[0].changed;
    assert!(page.placements.iter().all(|placed| placed.changed == first));
    assert_eq!(page.through, first);
    let rest = engine.placements("shop", page.through, 1).unwrap();
    assert!(rest.placements.is_empty());
    assert_eq!(rest.through, rest.head);
}

#[test]
fn a_review_that_settles_reaches_the_source_that_follows() {
    let engine = populated();
    let seen = engine.head().unwrap();
    let depot = record_id(&engine, "depot", "9");
    let anvils = identity(&engine, "shop", "1").unwrap();
    engine
        .author(
            person(),
            None,
            vec![Op::Assign {
                record: depot,
                from: None,
                to: Some(anvils),
            }],
        )
        .unwrap();
    let settled = engine.placements("depot", seen, 100).unwrap();
    assert_eq!(states(&settled), [("9".into(), RowState::Placed)]);
    assert_eq!(settled.placements[0].identity, Some(anvils));
}

#[test]
fn a_source_the_project_does_not_declare_is_refused() {
    let engine = populated();
    assert!(matches!(
        engine.placements("shops", Seq::ZERO, 100),
        Err(Error::UndeclaredSource(source)) if source == "shops"
    ));
}
