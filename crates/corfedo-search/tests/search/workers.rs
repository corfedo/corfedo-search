//! Search with a pool of workers that fans out every step over more than one shard, on fixtures
//! that pin how the step deals with them: checks evaluated ahead are committed in rank order when
//! the ranks alternate between two shards, a thread that leaves out a candidate of its shard
//! makes the pass select again after the kept ranks run out, and hits with more captured ranges
//! than a run keeps are evaluated again when they are rendered. Each page equals the page without
//! workers.
use crate::common::fan_out_pool;
use crate::files::{Corpus, UNBOUNDED, file_hits, options};
use crate::support::*;
use corfedo_search::{SearchPage, WorkerPool};

fn pool() -> WorkerPool {
    fan_out_pool(4, Box::new(|| Some(Box::new(()) as Box<dyn Send>)))
}

/// The pages of `query` over `corpus` with `options` without and with a pool, after checking that
/// they are equal: results, `next` and partial reasons.
fn pages(corpus: &Corpus, query: &PreparedQuery, options: SearchOptions) -> SearchPage {
    let alone = corpus.search(query, options, UNBOUNDED, None).unwrap();
    let pool = pool();
    let pooled = corpus
        .search_with(query, options, UNBOUNDED, None, Some(&pool))
        .unwrap();
    assert_eq!(pooled.results, alone.results);
    assert_eq!(pooled.next, alone.next);
    assert_eq!(
        pooled.execution.partial_reasons,
        alone.execution.partial_reasons
    );
    pooled
}

fn paths(page: &SearchPage) -> Vec<&str> {
    file_hits(page)
        .iter()
        .map(|h| h.file.path.as_str())
        .collect()
}

/// `retry` and the phrase `retry budget`: a hit holds the phrase, and the more `retry` tokens a
/// file has the better it ranks.
fn phrase_query() -> PreparedQuery {
    prepare(and(vec![text("retry"), literal_query("retry budget")]))
}

#[test]
fn checks_ahead_over_two_shards_commit_in_rank_order() {
    // Hits with 8 down to 3 `retry` tokens, the even ones in partition 0 and the odd ones in
    // partition 1: after the first hit is committed, the ranks of the run alternate between the
    // shards, so committing one shard's checks before the other's would misorder the page.
    let mut parts = vec![vec![], vec![]];
    for k in (3..=8).rev() {
        let content = format!("retry budget\n{}\n", "retry ".repeat(k));
        parts[k % 2].push(file(&format!("src/h{k}.rs"), &content));
    }
    let corpus = Corpus::served(repository(1, parts));
    let max = SearchOptions::default().max_file_bytes;
    for result_type in [ResultType::FileMatch, ResultType::FileName] {
        let page = pages(&corpus, &phrase_query(), options(result_type, 10, max));
        assert_eq!(
            paths(&page),
            [
                "src/h8.rs",
                "src/h7.rs",
                "src/h6.rs",
                "src/h5.rs",
                "src/h4.rs",
                "src/h3.rs"
            ]
        );
        assert_eq!(page.next, None);
    }
}

#[test]
fn a_thread_that_leaves_out_a_candidate_makes_the_pass_select_again() {
    // One place, so a pass of the inexact tree keeps 8 ranks. Partition 0 holds 8 rejections,
    // which rank first, and the only hit `z/last.rs`; partition 1 holds every quadgram of the
    // phrase over two files, so the superindex admits it, but no candidate. The thread that takes
    // partition 0 leaves out the hit; the pass's 8 kept ranks are rejected and the next pass
    // selects the hit.
    let mut first = vec![file("z/last.rs", "retry budget\n")];
    for k in 2..=9 {
        let content = format!("retry budge\nbudget{}\n", " retry".repeat(k));
        first.push(file(&format!("r/r{k}.rs"), &content));
    }
    let second = vec![
        file("x/one.rs", "retry budge\n"),
        file("x/two.rs", "budget\n"),
    ];
    let corpus = Corpus::served(repository(1, vec![first, second]));
    let max = SearchOptions::default().max_file_bytes;
    for result_type in [ResultType::FileMatch, ResultType::FileName] {
        let page = pages(&corpus, &phrase_query(), options(result_type, 1, max));
        assert_eq!(paths(&page), ["z/last.rs"]);
        assert_eq!(page.next, None);
        assert_eq!(page.shards_pruned, 0, "both shards are selected");
        assert_eq!(page.execution.artifacts_examined, 4, "two passes");
    }
}

#[test]
fn hits_with_more_ranges_than_a_run_keeps_render_as_without_workers() {
    // 24 files of 70 KiB matching `a` at every byte but the line ends, 12 per partition: each
    // hit captures the 65,537 ranges a hit's capture holds at most, and a run of 20 hits
    // captures more than a run keeps, so some of its hits keep their truth only and are
    // evaluated again when they are rendered.
    let content = format!("{}\n", "a".repeat(63)).repeat(1100);
    let parts = (0..2)
        .map(|p| {
            (0..12)
                .map(|i| file(&format!("src/a{p}{i:02}.rs"), &content))
                .collect()
        })
        .collect();
    let corpus = Corpus::served(repository(1, parts));
    let max = SearchOptions::default().max_file_bytes;
    let page = pages(
        &corpus,
        &prepare(literal_query("a")),
        options(ResultType::FileMatch, 20, max),
    );
    assert_eq!(page.results.len(), 20);
    assert!(file_hits(&page).iter().all(|h| {
        h.content_match
            .as_ref()
            .is_some_and(|c| !c.ranges.is_empty())
    }));
}
