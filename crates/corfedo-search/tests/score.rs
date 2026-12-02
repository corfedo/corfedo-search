//! The score formula, its rounding to relevance and the order key of a ranked file.
use corfedo_model::{FilePosition, RepositoryId};
use corfedo_query::SymbolKind;
use corfedo_query::analysis::{Term, TermKind, TermRole, TraitPreference};
use corfedo_scoring::FileTraits;
use corfedo_search::order::{FILE_MATCH, FILE_NAME, parse_ranked, ranked};
use corfedo_search::plan::tokens::TokenEvidence;
use corfedo_search::score::*;
use corfedo_search::{HitIdentity, RankKey};

fn term(text: &str, role: TermRole) -> Term {
    Term {
        text: text.into(),
        kind: TermKind::Word,
        role,
        variants: vec![],
    }
}

fn position(repository: u64, partition: u32, file: u32) -> FilePosition {
    FilePosition {
        repository_id: RepositoryId::new(repository).unwrap(),
        partition,
        file_ordinal: file,
    }
}

fn tokens(count: u32, declared: bool, path: bool, file: bool) -> TokenEvidence {
    TokenEvidence {
        count,
        declared,
        path,
        file,
    }
}

#[test]
fn term_weights_divide_idf_by_its_mean() {
    let terms = [
        term("alpha", TermRole::Topic),
        term("beta", TermRole::Request),
    ];
    let weights = term_weights(&terms, 100, &[1, 50]);
    let idf = [(1.0f64 + 100.0 / 2.0).ln(), (1.0f64 + 100.0 / 51.0).ln()];
    let mean = (idf[0] + idf[1]) / 2.0;
    assert_eq!(weights, [idf[0] / mean, 0.2 * (idf[1] / mean)]);
    // The normalised idf averages 1.
    assert!(((weights[0] + weights[1] / 0.2) / 2.0 - 1.0).abs() < 1e-12);
    // Equal frequencies give every term its role weight.
    assert_eq!(term_weights(&terms, 9, &[3, 3]), [1.0, 0.2]);
    assert!(term_weights(&[], 9, &[]).is_empty());
    // A build without files: every idf is 0, so each ratio is 1.
    assert_eq!(term_weights(&terms, 0, &[0, 0]), [1.0, 0.2]);
}

/// The search gives a query with one ranking term its role weight without reading build
/// statistics: whatever `N` and `df` are, the term's idf ratio is exactly 1.
#[test]
fn one_term_weighs_its_role_weight_whatever_the_statistics() {
    for role in [TermRole::Topic, TermRole::Request] {
        let terms = [term("alpha", role)];
        for files in [0, 1, 2, 7, 100, 4_093, 1 << 20, u64::from(u32::MAX) * 64] {
            for df in [0, 1, files / 3, files.saturating_sub(1), files, files * 2] {
                assert_eq!(
                    term_weights(&terms, files, &[df]),
                    [weight(role)],
                    "{files} files, df {df}"
                );
            }
        }
    }
}

#[test]
fn evidence_sums_its_signals() {
    assert_eq!(evidence(tokens(0, false, false, false), 0.0), 0.0);
    assert_eq!(evidence(tokens(2, false, false, false), 0.0), 0.5);
    assert_eq!(
        evidence(tokens(2, true, false, true), 2.0),
        0.5 + 1.5 + 2.0 + 1.0
    );
    assert_eq!(
        evidence(tokens(6, true, true, true), 3.0),
        0.75 + 1.5 + 3.0 + 2.0
    );
    assert_eq!(definition_factor(SymbolKind::Class), 3.0);
    assert_eq!(definition_factor(SymbolKind::Struct), 2.5);
    assert_eq!(definition_factor(SymbolKind::Variable), 1.0);
}

#[test]
fn prior_and_module_factors() {
    let traits = |test, generated, vendor, binary| FileTraits {
        test,
        generated,
        vendor,
        binary,
    };
    let none = TraitPreference::default();
    let tests = TraitPreference {
        tests: true,
        generated: false,
    };
    let generated = TraitPreference {
        tests: false,
        generated: true,
    };
    assert_eq!(prior(FileTraits::default(), none), 1.0);
    assert_eq!(prior(traits(true, false, false, false), none), 0.5);
    assert_eq!(prior(traits(true, false, false, false), tests), 1.0);
    assert_eq!(prior(traits(false, true, false, false), generated), 1.0);
    assert_eq!(prior(traits(true, true, false, false), none), 0.25);
    assert_eq!(prior(traits(true, false, true, false), none), 0.5 * 0.2);
    assert_eq!(prior(traits(false, false, true, true), tests), 0.2 * 0.2);
    assert_eq!(module_factor(Some(0)), 1.5);
    assert_eq!(module_factor(Some(3)), 1.25);
    assert_eq!(module_factor(Some(99)), 1.0 + 0.5 / 34.0);
    assert_eq!(module_factor(Some(MODULE_DEPTH as u32)), 1.0);
    assert_eq!(module_factor(None), 1.0);
}

#[test]
fn score_multiplies_prior_module_and_the_weighted_sum() {
    let terms = [
        term("alpha", TermRole::Topic),
        term("beta", TermRole::Request),
    ];
    let weights = term_weights(&terms, 9, &[3, 3]);
    let per_term = [
        evidence(tokens(2, true, false, false), 0.0),
        evidence(tokens(0, false, true, false), 0.0),
    ];
    let s = score(0.5, module_factor(Some(0)), &weights, |t| per_term[t]);
    assert_eq!(s, 0.5 * 1.5 * (1.0 * 2.0 + 0.2 * 1.0));
    assert_eq!(relevance(s), 1_650_000);
    // The sum runs over the terms in their order.
    let mut seen = vec![];
    score(1.0, 1.0, &weights, |t| {
        seen.push(t);
        0.0
    });
    assert_eq!(seen, [0, 1]);
    // With ranking terms a file without evidence has relevance 0.
    assert_eq!(relevance(score(1.0, 1.5, &weights, |_| 0.0)), 0);
}

#[test]
fn without_ranking_terms_the_sum_is_one() {
    assert_eq!(score(0.5, 1.0, &[], |_| unreachable!()), 0.5);
    assert_eq!(
        relevance(score(0.25, module_factor(Some(0)), &[], |_| 0.0)),
        375_000
    );
    assert_eq!(relevance(score(1.0, 1.0, &[], |_| 0.0)), 1_000_000);
}

#[test]
fn relevance_rounds_to_millionths() {
    assert_eq!(relevance(0.0), 0);
    assert_eq!(relevance(0.000_000_4), 0);
    assert_eq!(relevance(0.000_000_6), 1);
    assert_eq!(relevance(0.123_456_4), 123_456);
    assert_eq!(relevance(0.123_456_6), 123_457);
    assert_eq!(relevance(2.5), 2_500_000);
}

#[test]
fn order_key_uses_the_ranked_layout() {
    let at = position(7, 2, 9);
    let key = order_key(FILE_MATCH, 1_650_000, Some(4), at);
    assert_eq!(key.len(), 29);
    assert_eq!(key[0], FILE_MATCH);
    let rank = RankKey::new(1_650_000, 4, HitIdentity { file: at });
    assert_eq!(key, ranked(FILE_MATCH, &rank));
    assert_eq!(parse_ranked(FILE_MATCH, &key), Some(rank));
    let none = parse_ranked(FILE_MATCH, &order_key(FILE_MATCH, 5, None, at)).unwrap();
    assert_eq!(none.module_rank, MODULE_DEPTH as u32);
    // A rank at or above the depth is no rank, as for the module factor.
    for rank in [MODULE_DEPTH as u32, MODULE_DEPTH as u32 + 1, u32::MAX] {
        assert_eq!(
            order_key(FILE_MATCH, 5, Some(rank), at),
            order_key(FILE_MATCH, 5, None, at)
        );
    }
    let name = order_key(FILE_NAME, 5, None, at);
    assert_eq!(name[0], FILE_NAME);
    assert_eq!(name[1..], order_key(FILE_MATCH, 5, None, at)[1..]);
}

#[test]
fn order_keys_order_by_relevance_then_module_rank_then_position() {
    let keys = [
        order_key(FILE_MATCH, 2_000_000, None, position(9, 9, 9)),
        order_key(FILE_MATCH, 1_000_001, None, position(9, 9, 9)),
        order_key(FILE_MATCH, 1_000_000, Some(0), position(9, 9, 9)),
        order_key(FILE_MATCH, 1_000_000, Some(7), position(1, 0, 0)),
        order_key(FILE_MATCH, 1_000_000, None, position(1, 0, 0)),
        order_key(FILE_MATCH, 1_000_000, None, position(1, 0, 5)),
        order_key(FILE_MATCH, 1_000_000, None, position(1, 1, 0)),
        order_key(FILE_MATCH, 1_000_000, None, position(2, 0, 0)),
        order_key(FILE_MATCH, 0, Some(0), position(1, 0, 0)),
    ];
    for pair in keys.windows(2) {
        assert!(pair[0] < pair[1], "{:?} before {:?}", pair[0], pair[1]);
    }
}
