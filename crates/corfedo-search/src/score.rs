//! The score of a ranked file and its order key.
//!
//! A file's score is
//!
//! `prior × module × Σ_t w_t · idf_t · (count_t/(count_t + 2) + 1.5·declared_t + definition_t + path_t + file_t)`
//!
//! in 64-bit floats, the sum running over the query's ranking terms in their order; without
//! ranking terms the sum is 1. `w` is 1 for topic and 0.2 for request terms; `idf_t` is
//! `ln(1 + N/(1 + df_t))` over the files of the repository's build, divided by its mean over the
//! ranking terms; `prior` is the file's trait factor under the query's preference; `module` is
//! `1 + 0.5/(1 + rank/3)` for a file directly in one of the first [`MODULE_DEPTH`] modules of the
//! module ranking and 1 otherwise. A file's relevance is `round(score × 1,000,000)`.
//!
//! Files order by relevance descending, then by module rank ([`MODULE_DEPTH`] for none), then by
//! position (repository, partition, file): the layout of [`crate::order::ranked`].
use crate::plan::tokens::TokenEvidence;
use crate::{HitIdentity, RankKey};
use corfedo_model::FilePosition;
use corfedo_query::SymbolKind;
use corfedo_query::analysis::{Term, TermRole, TraitPreference};
use corfedo_scoring::FileTraits;

pub use corfedo_discovery::MODULE_DEPTH;
/// The weight of topic terms.
pub const TOPIC_WEIGHT: f64 = 1.0;
/// The weight of request terms.
pub const REQUEST_WEIGHT: f64 = 0.2;
/// The relevance of a score of 1.
pub const RELEVANCE_SCALE: f64 = 1_000_000.0;

/// The weight of a term by its role.
pub fn weight(role: TermRole) -> f64 {
    match role {
        TermRole::Topic => TOPIC_WEIGHT,
        TermRole::Request => REQUEST_WEIGHT,
    }
}

/// Per ranking term, `w_t · idf_t`: its weight times `ln(1 + files/(1 + df_t))` divided by the
/// mean of that idf over the ranking terms. `df` holds one document frequency per term and
/// `files` is the `N` of the repository's build. When the mean is 0, as for a build without
/// files, each term's idf ratio is 1.
pub fn term_weights(terms: &[Term], files: u64, df: &[u64]) -> Vec<f64> {
    assert_eq!(terms.len(), df.len(), "one document frequency per term");
    let idf: Vec<f64> = df
        .iter()
        .map(|d| (1.0 + files as f64 / (1.0 + *d as f64)).ln())
        .collect();
    let mean = idf.iter().sum::<f64>() / idf.len().max(1) as f64;
    terms
        .iter()
        .zip(&idf)
        .map(|(term, idf)| weight(term.role) * if mean == 0.0 { 1.0 } else { idf / mean })
        .collect()
}

/// A term's evidence in a file: `count/(count + 2) + 1.5·declared + definition + path + file`.
pub fn evidence(tokens: TokenEvidence, definition: f64) -> f64 {
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    let count = f64::from(tokens.count);
    count / (count + 2.0)
        + 1.5 * flag(tokens.declared)
        + definition
        + flag(tokens.path)
        + flag(tokens.file)
}

/// The kind factor of a declaration ([`corfedo_scoring::symbol_kind_factor`]), the
/// `definition` of a symbol term whose text a declaration's name equals.
pub fn definition_factor(kind: SymbolKind) -> f64 {
    f64::from(corfedo_scoring::symbol_kind_factor(kind))
}

/// The trait factor of a file under the query's preference: test files 0.5 unless the query
/// prefers tests, generated files 0.5 unless it prefers generated files, vendor and binary
/// files 0.2 each; factors of several traits multiply.
pub fn prior(traits: FileTraits, preference: TraitPreference) -> f64 {
    let mut factor = 1.0;
    if traits.test && !preference.tests {
        factor *= 0.5;
    }
    if traits.generated && !preference.generated {
        factor *= 0.5;
    }
    if traits.vendor {
        factor *= 0.2;
    }
    if traits.binary {
        factor *= 0.2;
    }
    factor
}

/// The module factor of a file directly in the module of rank `rank`: `1 + 0.5/(1 + rank/3)`
/// for a rank below [`MODULE_DEPTH`], 1 for a higher rank or none.
pub fn module_factor(rank: Option<u32>) -> f64 {
    match rank {
        Some(rank) if (rank as usize) < MODULE_DEPTH => 1.0 + 0.5 / (1.0 + f64::from(rank) / 3.0),
        _ => 1.0,
    }
}

/// `prior × module × Σ_t weights[t] · evidence(t)` over the ranking terms in their order, with
/// `weights` from [`term_weights`] and `evidence(t)` from [`evidence`]; the sum is 1 without
/// ranking terms.
pub fn score(
    prior: f64,
    module: f64,
    weights: &[f64],
    mut evidence: impl FnMut(usize) -> f64,
) -> f64 {
    let sum = if weights.is_empty() {
        1.0
    } else {
        let mut sum = 0.0;
        for (t, w) in weights.iter().enumerate() {
            sum = add_term(sum, *w, evidence(t));
        }
        sum
    };
    combine(prior, module, sum)
}

/// `sum + weight · evidence`: the sum of [`score`] after one more term.
#[inline]
pub fn add_term(sum: f64, weight: f64, evidence: f64) -> f64 {
    sum + weight * evidence
}

/// `prior × module × sum`: [`score`] from its sum over the terms.
#[inline]
pub fn combine(prior: f64, module: f64, sum: f64) -> f64 {
    prior * module * sum
}

/// `round(score × 1,000,000)`.
pub fn relevance(score: f64) -> i64 {
    (score * RELEVANCE_SCALE).round() as i64
}

/// The rank of a file: its relevance, its module rank ([`MODULE_DEPTH`] without one or for one
/// at or above it, as [`module_factor`] counts it) and its position.
pub fn rank(relevance: i64, module_rank: Option<u32>, position: FilePosition) -> RankKey {
    RankKey::new(
        relevance,
        module_rank.map_or(MODULE_DEPTH as u32, |r| r.min(MODULE_DEPTH as u32)),
        HitIdentity { file: position },
    )
}

/// The order key of a file of `projection`: the projection byte, then of its [`rank`]
/// `i64::MAX − relevance`, the module rank and the position; 29 bytes that compare as unsigned
/// bytes like the order they encode.
pub fn order_key(
    projection: u8,
    relevance: i64,
    module_rank: Option<u32>,
    position: FilePosition,
) -> Vec<u8> {
    crate::order::ranked(projection, &rank(relevance, module_rank, position))
}
