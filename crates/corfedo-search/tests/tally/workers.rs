use super::support::*;
use corfedo_model::*;
use corfedo_query::SearchAst;
use corfedo_search::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn an_unstopped_step_does_not_depend_on_the_worker_count() {
    let engine = corpus();
    let granted: Vec<Arc<AtomicUsize>> = (1..=8).map(|_| Arc::default()).collect();
    let pools: Vec<_> = (1..=8)
        .map(|n| counted_pool(n, granted[n - 1].clone()))
        .collect();
    for query in queries() {
        let all = expected(&engine, &query);
        // From the start, from inside shards, from shard ends and from between shards.
        let mut positions: Vec<Option<FilePosition>> = vec![None];
        positions.extend(all.files.iter().step_by(11).map(|(p, _)| Some(*p)));
        positions.push(Some(position(1, 0, u32::MAX)));
        positions.push(Some(position(3, 0, u32::MAX)));
        for after in positions {
            let mut request = tally_request(&engine, query.clone());
            request.after = after;
            let single = tally(&engine, &request, None).unwrap();
            check_step(&request, &single, &all);
            assert_eq!(single.next, None);
            for (n, pool) in pools.iter().enumerate() {
                for _ in 0..2 {
                    let step = tally(&engine, &request, Some(pool)).unwrap();
                    // Every shard is prepared and every candidate dealt with once, whichever
                    // thread takes it.
                    assert_eq!(
                        step,
                        single,
                        "{query:?} after {after:?} {:?} {n}",
                        pool.limits()
                    );
                }
            }
        }
    }
    // One thread is the calling thread alone; every larger pool granted workers.
    let granted: Vec<usize> = granted.iter().map(|g| g.load(Ordering::Acquire)).collect();
    assert_eq!(granted[0], 0);
    assert!(granted[1..].iter().all(|n| *n > 0), "{granted:?}");
}

#[test]
fn a_parallel_step_progresses_wherever_the_single_thread_step_does() {
    let engine = corpus();
    let granted = Arc::new(AtomicUsize::new(0));
    let workers = counted_pool(8, granted.clone());
    let query = literal_query("needle");
    let all = expected(&engine, &query);
    let preparation = preparation(&query);
    let positions: Vec<Option<FilePosition>> = std::iter::once(None)
        .chain(all.files.iter().step_by(9).map(|(p, _)| Some(*p)))
        .collect();
    let (mut progressed, mut refused) = (0, 0);
    for extra in (0..3_000).step_by(75) {
        for after in &positions {
            let mut request = tally_request(&engine, query.clone());
            request.budget = budget(preparation + 10 * 64 + extra);
            request.after = *after;
            match tally(&engine, &request, None) {
                Ok(single) => {
                    progressed += 1;
                    check_step(&request, &single, &all);
                    let step = tally(&engine, &request, Some(&workers))
                        .unwrap_or_else(|e| panic!("{e:?} at {extra} after {after:?}"));
                    check_step(&request, &step, &all);
                }
                Err(SearchError::NoProgress(stop)) => {
                    refused += 1;
                    assert_eq!(stop.reason, PartialReason::WorkLimit);
                    assert!(stop.execution.work_units <= request.budget.max_work_units);
                }
                Err(e) => panic!("{e:?}"),
            }
        }
    }
    assert!(progressed > 100 && refused > 10, "{progressed} {refused}");
    assert!(granted.load(Ordering::Acquire) > 0);
}

/// One repository over fourteen shards of 1,024 files, each file in a language of its own with
/// a `label`-byte label. With 128-byte labels twelve shards' entries fit the response, thirteen do
/// not; with 124-byte labels thirteen fit, with 20,352 bytes to spare.
fn languages_corpus(label: usize) -> SearchEngine {
    let engine = SearchEngine::new();
    let fixtures: Vec<_> = (0..14u32)
        .map(|partition| {
            let files = (0..1024u32)
                .map(|i| {
                    let mut f = file(&format!("p{partition:02}/f{i:04}.txt"), "x");
                    f.language = format!("{:0>label$}", partition * 1024 + i);
                    f
                })
                .collect();
            fixture(identity(1, 1), partition, 14, files)
        })
        .collect();
    install(&engine, &fixtures, 1);
    engine
}

#[test]
fn a_step_whose_entries_would_exceed_the_response_stops_before_their_shard() {
    let engine = languages_corpus(128);
    let request = unbounded_request(&engine, &[1], SearchAst::MatchAll);
    for workers in [None, Some(&pool(4))] {
        let first = tally(&engine, &request, workers).unwrap();
        assert_eq!(
            first.execution.partial_reasons,
            [PartialReason::OutputTruncated]
        );
        assert_eq!(first.next, Some(position(1, 11, u32::MAX)));
        assert_eq!(first.files, 12 * 1024);
        assert_eq!(first.languages.len(), 12 * 1024);
        let bytes = TALLY_OVERHEAD_BYTES
            + TALLY_ENTRY_BYTES * (1 + first.languages.len())
            + first.languages.keys().map(String::len).sum::<usize>();
        assert!(bytes <= MAX_RESPONSE_BYTES);
        let mut next = request.clone();
        next.after = first.next;
        let second = tally(&engine, &next, workers).unwrap();
        assert!(second.execution.complete());
        assert_eq!((second.files, second.next), (2 * 1024, None));
    }
}

#[test]
fn the_unsearched_texts_take_their_bytes_of_the_response_before_the_entries() {
    let engine = languages_corpus(124);
    // Four distinct texts of filler words, about 60 KiB with their framing.
    let texts: Vec<String> = (1..=4)
        .map(|k| {
            let mut t = "of ".repeat(k);
            while t.len() + "the ".len() <= 15_000 {
                t.push_str("the ");
            }
            t.trim_end().to_owned()
        })
        .collect();
    let listed: usize = texts
        .iter()
        .map(|t| t.len() + UNSEARCHED_TEXT_OVERHEAD_BYTES)
        .sum();
    let bytes = |step: &TallyStep| {
        TALLY_OVERHEAD_BYTES
            + TALLY_ENTRY_BYTES * (step.repositories.len() + step.languages.len())
            + step.languages.keys().map(String::len).sum::<usize>()
    };
    let plain = unbounded_request(&engine, &[1], SearchAst::MatchAll);
    let request = unbounded_request(
        &engine,
        &[1],
        SearchAst::And(
            std::iter::once(SearchAst::MatchAll)
                .chain(texts.iter().map(|t| text(t)))
                .collect(),
        ),
    );
    for workers in [None, Some(&pool(4))] {
        // Without the texts thirteen shards' entries fit.
        let without = tally(&engine, &plain, workers).unwrap();
        assert_eq!(without.next, Some(position(1, 12, u32::MAX)));
        assert!(bytes(&without) + listed > MAX_RESPONSE_BYTES);
        let first = tally(&engine, &request, workers).unwrap();
        assert_eq!(first.unsearched_texts, texts);
        assert_eq!(
            first.execution.partial_reasons,
            [PartialReason::OutputTruncated]
        );
        assert_eq!(first.next, Some(position(1, 11, u32::MAX)));
        assert_eq!(first.files, 12 * 1024);
        assert!(bytes(&first) + listed <= MAX_RESPONSE_BYTES);
        let mut next = request.clone();
        next.after = first.next;
        let second = tally(&engine, &next, workers).unwrap();
        assert!(second.execution.complete());
        assert_eq!((second.files, second.next), (2 * 1024, None));
    }
}

/// Four repositories over 28 shards of 1,024 files with 128-byte labels: half of each shard's
/// labels are shared by every shard, the other half its own. Twenty-four shards' entries fit
/// the response, twenty-five do not; a thread that takes some shards sees fewer distinct labels
/// than the merge.
fn shared_languages_corpus() -> SearchEngine {
    let engine = SearchEngine::new();
    let mut fixtures = vec![];
    for shard in 0..28u32 {
        let (repository, partition) = (u64::from(shard / 7) + 1, shard % 7);
        let files = (0..1024u32)
            .map(|i| {
                let mut f = file(&format!("p{partition}/f{i:04}.txt"), "x");
                f.language = if i % 2 == 0 {
                    format!("shared{i:0>122}")
                } else {
                    format!("own{:0>125}", shard * 1024 + i)
                };
                f
            })
            .collect();
        fixtures.push(fixture(
            identity(repository, u128::from(repository)),
            partition,
            7,
            files,
        ));
    }
    install(&engine, &fixtures, 1);
    engine
}

#[test]
fn a_response_size_stop_with_shared_labels_does_not_depend_on_the_worker_count() {
    let engine = shared_languages_corpus();
    let request = unbounded_request(&engine, &[1, 2, 3, 4], SearchAst::MatchAll);
    let granted = Arc::new(AtomicUsize::new(0));
    let pools: Vec<_> = [2, 4, 8]
        .into_iter()
        .map(|n| counted_pool(n, granted.clone()))
        .collect();
    let mut expected = vec![];
    let mut single = request.clone();
    loop {
        let step = tally(&engine, &single, None).unwrap();
        let next = step.next;
        expected.push((single.clone(), step));
        let Some(next) = next else { break };
        single.after = Some(next);
    }
    // The first step ends after 24 shards, the end of repository 4's third shard.
    let first = &expected[0].1;
    assert_eq!(
        first.execution.partial_reasons,
        [PartialReason::OutputTruncated]
    );
    assert_eq!(first.next, Some(position(4, 2, u32::MAX)));
    assert_eq!(first.files, 24 * 1024);
    assert_eq!(first.languages.len(), 512 + 24 * 512);
    assert_eq!(first.repositories.len(), 4);
    let bytes = TALLY_OVERHEAD_BYTES
        + TALLY_ENTRY_BYTES * (first.repositories.len() + first.languages.len())
        + first.languages.keys().map(String::len).sum::<usize>();
    assert!(bytes <= MAX_RESPONSE_BYTES);
    assert_eq!(expected.len(), 2);
    assert_eq!(
        expected.iter().map(|(_, s)| s.files).sum::<u64>(),
        28 * 1024
    );
    for pool in &pools {
        for _ in 0..2 {
            for (request, single) in &expected {
                let step = tally(&engine, request, Some(pool)).unwrap();
                assert_eq!(
                    (&step.next, &step.execution.partial_reasons, &step.files),
                    (
                        &single.next,
                        &single.execution.partial_reasons,
                        &single.files
                    ),
                    "{:?}",
                    pool.limits()
                );
                assert_eq!(Counts::of(&step), Counts::of(single));
            }
        }
    }
    assert!(granted.load(Ordering::Acquire) > 0);
}
