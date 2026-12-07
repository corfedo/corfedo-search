//! The module ranking rounds of a search across nodes, and the searches that rank no modules.
//!
//! A node's statistics and candidates spend the query plan's preparation units and the ranking's
//! work, and under every budget below that they make no progress; under that budget they answer
//! in full. A search without a module text and a search for repositories read no module index:
//! they succeed when it does not hold a pinned build's partition 0.
use crate::common::{budget, tenant};
use crate::files::{UNBOUNDED, options};
use crate::plan::QueryPlan;
use crate::rounds::{Node, deadline, exact, meter, small};
use crate::support::*;
use corfedo_discovery::{ModuleQuery, ModuleStatistics, index::DiscoverySnapshot};
use corfedo_model::ExecutionSummary;
use corfedo_search::{Cancellation, ModuleSource, SearchError, SearchRequest};

/// The work of `step`, which runs within the units it is given, without a limit; under every
/// budget below it `step` makes no progress, and under that budget it returns the result it
/// returns without a limit. A budget of no units is invalid.
fn under_every_budget<T: PartialEq + std::fmt::Debug>(
    case: &str,
    step: impl Fn(u64) -> Result<(T, ExecutionSummary), SearchError>,
) -> u64 {
    let (full, execution) = step(UNBOUNDED).unwrap();
    let work = execution.work_units;
    for units in 1..=work {
        match step(units) {
            Err(SearchError::NoProgress(_)) if units < work => {}
            Ok((result, _)) if units == work => assert_eq!(result, full, "{case}"),
            other => panic!("{case}: {units} of {work} units: {other:?}"),
        }
    }
    work
}

/// The request of `node` for `query` within `units`.
fn request(node: &Node, query: &PreparedQuery, units: u64) -> SearchRequest {
    let mut request = node.request(query, SearchOptions::default(), None);
    request.budget = budget(units);
    request
}

#[test]
fn the_module_steps_stop_or_answer_in_full_under_every_budget() {
    let (node, query) = small();
    let module_query = ModuleQuery::new(query.module_text(), query.trait_preference().tests);
    let preparation = (QueryPlan::from_prepared(query.clone()).unwrap()).preparation_units();
    assert!(preparation > 0);
    let pinned = node.modules.pinned(tenant(), &node.pins).unwrap();

    let work = under_every_budget("statistics", |units| {
        (node.engine).module_statistics(
            &node.modules,
            &request(&node, &query, units),
            &module_query,
            Cancellation::default(),
            deadline(),
        )
    });
    let mut ranking = meter();
    let statistics = pinned.statistics(&module_query, &mut ranking).unwrap();
    assert_eq!(work, preparation + ranking.summary().work_units);

    let mut sum = ModuleStatistics::empty(&module_query);
    sum.add(&statistics).unwrap();
    let work = under_every_budget("candidates", |units| {
        (node.engine)
            .module_candidates(
                &node.modules,
                &request(&node, &query, units),
                &module_query,
                &sum,
                Cancellation::default(),
                deadline(),
            )
            .map(|(candidates, execution)| (exact(&candidates), execution))
    });
    let mut ranking = meter();
    let candidates = (pinned.candidates(&module_query, &sum, &mut ranking))
        .unwrap()
        .unwrap();
    assert!(!candidates.is_empty());
    assert_eq!(work, preparation + ranking.summary().work_units);
}

#[test]
fn searches_that_rank_no_modules_need_no_pinned_partition_zero() {
    let (node, ranked) = small();
    // The same node with a module index that holds none of the pinned builds.
    let (mut bare, _) = small();
    bare.modules = DiscoverySnapshot::new(tenant());
    let unranked = prepare(text("retry"));
    assert!(unranked.module_text().is_empty());
    let max_file_bytes = SearchOptions::default().max_file_bytes;
    for result_type in [ResultType::FileMatch, ResultType::FileName] {
        let options = options(result_type, 200, max_file_bytes);
        assert!(matches!(
            bare.search(ModuleSource::Index(&bare.modules), &ranked, options, None),
            Err(SearchError::MissingBuilds)
        ));
        let want =
            (node.search(ModuleSource::Index(&node.modules), &unranked, options, None)).unwrap();
        assert!(!want.results.is_empty(), "{result_type:?}");
        let page =
            (bare.search(ModuleSource::Index(&bare.modules), &unranked, options, None)).unwrap();
        assert_eq!(page.results, want.results, "{result_type:?}");
    }
    let options = options(ResultType::Repository, 200, max_file_bytes);
    for query in [&ranked, &unranked] {
        let want = (node.search(ModuleSource::Index(&node.modules), query, options, None)).unwrap();
        assert!(!want.results.is_empty());
        let page = (bare.search(ModuleSource::Index(&bare.modules), query, options, None)).unwrap();
        assert_eq!(page.results, want.results);
    }
}
