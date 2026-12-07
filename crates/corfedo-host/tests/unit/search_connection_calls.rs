//! A connection may have as many calls in flight as compute admission and the ranking lane
//! have places together.
use super::super::test_support::node_config;
use super::*;

#[test]
fn a_connection_takes_the_compute_places_and_the_ranking_places() {
    // Compute slots and queue, then the places of compute admission and of the ranking lane.
    for (slots, queue, compute, ranking) in [
        (1, 0, 1, 1),
        (8, 8, 16, 9),
        (16, 8, 24, 10),
        (256, 4096, 4352, 4128),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut config = node_config(root.path());
        config.compute_slots = slots;
        config.compute_queue = queue;
        assert_eq!(
            connection_calls(&config),
            compute + ranking,
            "{slots} slots, {queue} waiting places"
        );
    }
}
