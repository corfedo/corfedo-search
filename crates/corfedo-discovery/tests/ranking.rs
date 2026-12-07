//! What the module ranking scores: the read scope, every evidence field, identifier frequencies,
//! stems, the test preference and the repositories the text names.
mod common;
use common::*;
use corfedo_discovery::{index::DiscoverySnapshot, *};
use corfedo_model::*;

/// The repositories of the ranked modules, in rank order.
fn repositories(snapshot: &DiscoverySnapshot, read: &[u64], text: &str) -> Vec<u64> {
    order(snapshot, read, text)
        .iter()
        .map(|m| m.repository_id.get())
        .collect()
}

/// A `buffer` module whose surface also has `extra`: modules of repositories whose names have
/// the same number of words get the same text score when their names and extras hold the same
/// words, so quality and the name lift alone order them.
fn twin(repo_id: u64, quality: u32, extra: &str) -> corfedo_module_extract::ModuleMetadata {
    let mut m = module(repo_id, "src/buffer", "buffer", quality);
    m.filenames.push(extra.into());
    m
}

#[test]
fn hidden_repositories_never_rank_and_every_field_matches() {
    let s = snapshot(vec![
        repository(
            1,
            "acme/service",
            1,
            vec![
                module(1, "src/rare", "rare", 500),
                module(1, "src/common", "common", 500),
            ],
        ),
        repository(
            99,
            "secret/service",
            99,
            (0..150)
                .map(|i| module(99, &format!("src/{i}"), "rare", 1000))
                .collect(),
        ),
    ]);
    assert_eq!(order(&s, &[1], "rare secret"), [key(1, "src/rare")]);
    // Imports, file names and the repository name are evidence.
    for text in ["framework", "Handler", "service"] {
        assert_eq!(order(&s, &[1], text).len(), 2, "{text}");
    }
    assert!(order(&s, &[], "rare").is_empty());
}

#[test]
fn zero_quality_and_test_modules_rank_after_better_ones() {
    let mut tests = module(1, "tests/auth", "jwt", 0);
    tests.category = "tests".into();
    let s = snapshot(vec![repository(
        1,
        "acme/kubernetes",
        1,
        vec![module(1, "src/auth", "jwt", 900), tests],
    )]);
    assert_eq!(
        order(&s, &[1], "jwt"),
        [key(1, "src/auth"), key(1, "tests/auth")]
    );
}

#[test]
fn every_term_is_retained_and_identifier_frequencies_count() {
    let mut low = module(1, "src/low", "shared", 500);
    low.concepts.clear();
    low.identifiers = vec![("shared".into(), 1)];
    let mut high = module(1, "src/high", "shared", 500);
    high.concepts.clear();
    high.identifiers = vec![("shared".into(), 20)];
    let mut tail = module(1, "src/tail", "rare", 0);
    tail.concepts.clear();
    tail.identifiers = (0..120).map(|i| (format!("term{i}"), 1)).collect();
    tail.identifiers.push(("lastunique".into(), 1));
    let s = snapshot(vec![repository(
        1,
        "acme/service",
        1,
        vec![low, high, tail],
    )]);
    assert_eq!(order(&s, &[1], "lastunique"), [key(1, "src/tail")]);
    assert_eq!(
        order(&s, &[1], "shared"),
        [key(1, "src/high"), key(1, "src/low")]
    );
    assert!(order(&s, &[1], "unknownterm").is_empty());
}

#[test]
fn stems_match_and_a_test_preference_lifts_test_modules() {
    let mut tests = module(1, "tests/parser", "parsing", 500);
    tests.category = "tests".into();
    let source = module(1, "src/parser", "parsed", 500);
    let s = snapshot(vec![repository(1, "acme/app", 1, vec![source, tests])]);
    // `parse`, `parsing` and `parsed` share the stem `pars`.
    assert_eq!(
        ranked(rank(&s, &[1], "parse", false).0),
        [key(1, "src/parser"), key(1, "tests/parser")]
    );
    assert_eq!(
        ranked(rank(&s, &[1], "parse", true).0),
        [key(1, "tests/parser"), key(1, "src/parser")]
    );
}

#[test]
fn a_named_library_outranks_a_consumer_that_uses_its_name() {
    let mut consumer = module(2, "src/remoting", "buffer", 500);
    consumer.identifiers.push(("netty".into(), 3));
    let s = snapshot(vec![
        repository(
            1,
            "acme/netty",
            1,
            vec![module(1, "src/buffer", "buffer", 50)],
        ),
        repository(2, "acme/dubbo", 2, vec![consumer]),
    ]);
    for text in ["netty buffer", "buffer Netty"] {
        assert_eq!(repositories(&s, &[1, 2], text)[0], 1, "{text}");
    }
}

#[test]
fn a_misread_name_does_not_override_the_rest_of_the_text() {
    // `framework` is a word of the text and the name of a repository; the module that matches
    // both words stays first.
    let mut testing = module(2, "src/testing", "test", 500);
    testing.identifiers.push(("framework".into(), 1));
    let s = snapshot(vec![
        repository(
            1,
            "laravel/framework",
            1,
            vec![module(1, "src/routing", "framework", 900)],
        ),
        repository(2, "acme/web", 2, vec![testing]),
    ]);
    assert_eq!(repositories(&s, &[1, 2], "test framework"), [2, 1]);
}

#[test]
fn a_named_leaf_leaves_out_the_other_repositories_of_its_organization() {
    // `acme` alone would name both repositories; with `netty` only acme/netty is named.
    let mut consumer = module(2, "src/remoting", "buffer", 1000);
    consumer.identifiers.push(("netty".into(), 3));
    let s = snapshot(vec![
        repository(
            1,
            "acme/netty",
            1,
            vec![module(1, "src/buffer", "buffer", 200)],
        ),
        repository(2, "acme/dubbo", 2, vec![consumer]),
    ]);
    assert_eq!(repositories(&s, &[1, 2], "acme netty buffer")[0], 1);
}

#[test]
fn an_organization_names_all_its_repositories() {
    // Without the lift other/gamma's quality puts it first.
    let s = snapshot(vec![
        repository(1, "acme/alpha", 1, vec![twin(1, 0, "other")]),
        repository(2, "acme/beta", 2, vec![twin(2, 0, "other")]),
        repository(3, "other/gamma", 3, vec![twin(3, 200, "acme")]),
    ]);
    assert_eq!(repositories(&s, &[1, 2, 3], "acme buffer"), [1, 2, 3]);
    assert_eq!(repositories(&s, &[1, 2, 3], "buffer"), [3, 1, 2]);
}

#[test]
fn a_name_outside_the_read_scope_names_nothing() {
    // acme/netty's leaf match leaves acme/dubbo out only when acme/netty is in scope.
    let s = snapshot(vec![
        repository(1, "acme/netty", 1, vec![twin(1, 0, "other")]),
        repository(2, "acme/dubbo", 2, vec![twin(2, 0, "other")]),
        repository(3, "other/gamma", 3, vec![twin(3, 200, "acme")]),
    ]);
    let text = "acme netty buffer";
    assert_eq!(repositories(&s, &[1, 2, 3], text), [1, 3, 2]);
    assert_eq!(repositories(&s, &[2, 3], text), [2, 3]);
    assert_eq!(
        repositories(&s, &[2, 3], "netty buffer"),
        repositories(&s, &[2, 3], "buffer")
    );
}

#[test]
fn repeated_and_stemmed_words_name_as_one_term() {
    // The lift at half coverage (×1.1) outweighs other/gamma's quality (×1.08); a third (×1.067)
    // would not.
    let s = snapshot(vec![
        repository(1, "acme/widgets", 1, vec![twin(1, 0, "other")]),
        repository(2, "other/gamma", 2, vec![twin(2, 320, "widgets")]),
    ]);
    for text in [
        "widget buffer",
        "widgets buffer",
        "Widget widget buffer",
        "widgets Widget buffers",
    ] {
        assert_eq!(repositories(&s, &[1, 2], text), [1, 2], "{text}");
    }
    assert_eq!(repositories(&s, &[1, 2], "buffer"), [2, 1]);
}

#[test]
fn a_one_segment_name_is_a_leaf_without_an_organization() {
    let s = snapshot(vec![
        repository(1, "netty", 1, vec![twin(1, 0, "other")]),
        repository(2, "gamma", 2, vec![twin(2, 200, "netty")]),
    ]);
    assert_eq!(repositories(&s, &[1, 2], "netty buffer"), [1, 2]);
    assert_eq!(repositories(&s, &[1, 2], "buffer"), [2, 1]);
}

#[test]
fn a_leaf_equal_to_its_organization_names_only_that_repository() {
    // `netty` is netty/netty's leaf and the organization of both; the leaf match leaves
    // netty/incubator out.
    let s = snapshot(vec![
        repository(1, "netty/netty", 1, vec![twin(1, 0, "incubator")]),
        repository(2, "netty/incubator", 2, vec![twin(2, 200, "netty")]),
    ]);
    assert_eq!(repositories(&s, &[1, 2], "netty buffer"), [1, 2]);
    assert_eq!(repositories(&s, &[1, 2], "buffer"), [2, 1]);
}

#[test]
fn the_name_that_covers_more_of_the_text_lifts_more() {
    // Both leaves match; corfedo-work covers two of the four terms (×1.1), corfedo one (×1.05),
    // which acme/corfedo's quality (×1.025) does not make up.
    let s = snapshot(vec![
        repository(1, "acme/corfedo", 1, vec![twin(1, 100, "work")]),
        repository(
            2,
            "acme/corfedo-work",
            2,
            vec![module(2, "src/buffer", "buffer", 0)],
        ),
    ]);
    assert_eq!(
        repositories(&s, &[1, 2], "corfedo work lease buffer"),
        [2, 1]
    );
    assert_eq!(repositories(&s, &[1, 2], "work buffer"), [1, 2]);
}

#[test]
fn the_leaf_rule_leaves_out_only_the_same_namespace() {
    // alpha/shared/payments' leaf match does not leave out beta/shared/ledger, a repository of
    // another group's `shared` subgroup.
    let s = snapshot(vec![
        repository(1, "alpha/shared/payments", 1, vec![twin(1, 0, "other")]),
        repository(2, "beta/shared/ledger", 2, vec![twin(2, 0, "other")]),
        repository(3, "gamma/misc/notes", 3, vec![twin(3, 200, "shared")]),
    ]);
    assert_eq!(
        repositories(&s, &[1, 2, 3], "shared payments buffer"),
        [1, 2, 3]
    );
}

#[test]
fn a_work_limit_inside_name_matching_stops_the_ranking() {
    // `acme` names 40 repositories: name matching spends 41 units for it and 1 for `buffer`, so
    // the budget stops before the modules are scored.
    let s = snapshot(
        (1..=40)
            .map(|r| repository(r, &format!("acme/r{r}"), r as u128, vec![twin(r, 0, "x")]))
            .collect(),
    );
    let ids: Vec<u64> = (1..=40).collect();
    let text = "acme buffer";
    let mut stopped = meter(text.len() as u64 + 1 + 41);
    assert_eq!(
        s.rank_modules(&scope(&ids), text, false, &mut stopped)
            .unwrap(),
        ModuleRanking::Stopped
    );
    assert!(
        stopped
            .summary()
            .partial_reasons
            .contains(&PartialReason::WorkLimit)
    );
    assert_eq!(order(&s, &ids, text).len(), 40);
}

#[test]
fn a_cancelled_ranking_is_stopped() {
    let s = snapshot(vec![repository(
        1,
        "acme/service",
        1,
        vec![module(1, "src/auth", "jwt", 900)],
    )]);
    let cancellation = Cancellation::default();
    cancellation.cancel();
    let mut meter = WorkMeter::new(ExecutionBudget::default(), cancellation).unwrap();
    assert_eq!(
        s.rank_modules(&scope(&[1]), "jwt", false, &mut meter)
            .unwrap(),
        ModuleRanking::Stopped
    );
    assert!(
        meter
            .summary()
            .partial_reasons
            .contains(&PartialReason::Cancelled)
    );
}

#[test]
fn a_narrow_scope_scores_only_its_builds_in_a_merged_segment_with_global_statistics() {
    let others: Vec<_> = (0..100)
        .map(|i| module(2, &format!("src/m{i:03}"), "parser", 500))
        .collect();
    let separate = snapshot(vec![
        repository(1, "acme/one", 1, vec![module(1, "src", "parser", 500)]),
        repository(2, "acme/two", 2, others),
    ]);
    let merged = compacted(&separate);
    assert_eq!(merged.segment_count(), 1);
    // Scoped to repository 1, the merged segment's lists also hold repository 2's modules; the
    // ranking reads repository 1's own lists instead, with the statistics of both.
    let (narrow, narrow_units) = rank(&merged, &[1], "parser", false);
    assert_eq!(narrow, rank(&separate, &[1], "parser", false).0);
    assert!(narrow_units < 100, "{narrow_units}");
    // Scoped to both, it walks the merged lists, a unit per posting, which reads no more than
    // the separate segments.
    let (wide, wide_units) = rank(&merged, &[1, 2], "parser", false);
    let (separate_wide, separate_units) = rank(&separate, &[1, 2], "parser", false);
    assert_eq!(wide, separate_wide);
    assert!(
        wide_units > 100 && wide_units <= separate_units,
        "{wide_units} against {separate_units}"
    );
    let mut short = meter(50);
    assert_eq!(
        merged
            .rank_modules(&scope(&[1, 2]), "parser", false, &mut short)
            .unwrap(),
        ModuleRanking::Stopped
    );
}

#[test]
fn scores_do_not_depend_on_where_a_module_falls_in_the_scoring_windows() {
    // Three builds of 3,000 modules: merged, their modules straddle the 4,096-module scoring
    // windows at other places than in their own segments. Modules hold one to three of the
    // text's terms, some in two fields, with various qualities and categories.
    const TERMS: [&str; 4] = ["parser", "lexer", "token", "grammar"];
    let build = |id: u64| {
        let modules = (0..3_000u32)
            .map(|i| {
                let n = i.wrapping_mul(2_654_435_761).rotate_left(id as u32) as usize;
                let mut m = module(id, &format!("src/m{i:05}"), TERMS[n % 4], n as u32 % 1_000);
                for extra in 0..n / 4 % 3 {
                    m.identifiers
                        .push((TERMS[(n / 16 + extra) % 4].into(), (n % 5 + 1) as u32));
                }
                if n.is_multiple_of(7) {
                    m.category = "tests".into();
                }
                // Merged, these modules sit on both sides of the window edges 4,096 and 8,192.
                if [0, 1_095, 1_096, 2_191, 2_192, 2_999].contains(&i) {
                    m.identifiers.push(("zephyr".into(), 1 + i % 3));
                }
                m
            })
            .collect();
        repository(id, &format!("acme/r{id}"), u128::from(id), modules)
    };
    let separate = snapshot(vec![build(1), build(2), build(3)]);
    let merged = compacted(&separate);
    assert_eq!(merged.segment_count(), 1);
    for (scope, prefer_tests) in [
        (&[1, 2, 3][..], false),
        (&[1, 2, 3][..], true),
        (&[2][..], false),
    ] {
        let text = "parser lexer token grammar";
        let (in_merged, _) = rank(&merged, scope, text, prefer_tests);
        let (in_separate, _) = rank(&separate, scope, text, prefer_tests);
        let in_merged = ranked(in_merged);
        assert_eq!(in_merged.len(), 100, "{scope:?}");
        assert_eq!(in_merged, ranked(in_separate), "{scope:?} {prefer_tests}");
    }
    // A rare term's merged lists are scored over the segment's parts, here with repository 2's
    // part out of scope between the scored ones and the windows.
    for scope in [&[1, 3][..], &[2][..], &[1, 2, 3][..]] {
        let in_merged = ranked(rank(&merged, scope, "zephyr", false).0);
        assert_eq!(in_merged.len(), 6 * scope.len(), "{scope:?}");
        assert_eq!(
            in_merged,
            ranked(rank(&separate, scope, "zephyr", false).0),
            "{scope:?}"
        );
    }
}
