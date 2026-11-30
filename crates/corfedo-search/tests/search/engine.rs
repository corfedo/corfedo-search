//! The engine's token lookups (`plan::tokens`) and score functions (`score`) against the
//! reference, on the hand-built fixtures and on seeded random corpora and queries: evidence per
//! file and term (all but `definition`, which the engine takes as an input), text-node files,
//! `N` and `df`, term factors, evidence values, priors, module factors, scores, relevance and
//! order keys.
use crate::common::Seed;
use crate::support::*;
use corfedo_model::{ExecutionBudget, WorkCancellation, WorkMeter};
use corfedo_query::analysis::Term;
use corfedo_search::plan::tokens::{self, TermForms, TokenEvidence};
use corfedo_search::score as engine;
use std::collections::BTreeMap;

fn meter() -> WorkMeter {
    WorkMeter::new(
        ExecutionBudget {
            deadline_ms: 60_000,
            max_work_units: 4 * 1024 * 1024 * 1024,
        },
        WorkCancellation::default(),
    )
    .unwrap()
}

fn forms(terms: &[Term]) -> Vec<TermForms> {
    terms.iter().map(TermForms::new).collect()
}

/// The texts of the text nodes of `ast`.
fn text_nodes<'a>(ast: &'a SearchAst, out: &mut Vec<&'a str>) {
    match ast {
        SearchAst::Text { text } => out.push(text),
        SearchAst::And(c) | SearchAst::Or(c) => c.iter().for_each(|n| text_nodes(n, out)),
        SearchAst::Not(c) => text_nodes(c, out),
        _ => {}
    }
}

fn token_evidence(e: &Evidence) -> TokenEvidence {
    TokenEvidence {
        count: e.count,
        declared: e.declared,
        path: e.path,
        file: e.file,
    }
}

/// Compares the engine with the reference for `query` over `fixtures` with `modules`; `case`
/// names the corpus and query in failures. Returns the hits with a module rank and the hits.
pub(crate) fn compare(
    fixtures: &[Fixture],
    query: &PreparedQuery,
    modules: &[ModuleKey],
    case: &str,
) -> (usize, usize) {
    let terms = query.ranking_terms();
    let ranking_forms = forms(terms);
    // A query without module text has no module ranking.
    let ranking: &[ModuleKey] = if query.module_text().is_empty() {
        &[]
    } else {
        modules
    };
    let mut texts = vec![];
    text_nodes(query.ast(), &mut texts);
    let mut keys = BTreeMap::new();
    for (repository, shards) in by_repository(&readers(fixtures)) {
        let expected = statistics(terms, &shards);
        let found = tokens::statistics(
            shards.iter().map(|r| r.token_postings()),
            &ranking_forms,
            &mut meter(),
        )
        .unwrap();
        assert_eq!(
            (found.files, &found.df),
            (expected.files, &expected.df),
            "{case}: statistics of {repository:?}"
        );
        let factors = factors(terms, &expected);
        let weights = engine::term_weights(terms, found.files, &found.df);
        assert_eq!(weights, factors, "{case}: term factors of {repository:?}");
        for reader in &shards {
            let postings = reader.token_postings();
            let all = files(reader);
            for text in &texts {
                let node = query.text_terms(text);
                let found = tokens::text_node_files(postings, &forms(node), &mut meter()).unwrap();
                let expected: Vec<u32> = all
                    .iter()
                    .filter(|f| node.iter().any(|t| evidence(t, f).any()))
                    .map(|f| f.position.file_ordinal)
                    .collect();
                assert_eq!(found, expected, "{case}: files of text node {text:?}");
            }
            let mut per_term = vec![];
            for (term, term_forms) in terms.iter().zip(&ranking_forms) {
                let found: BTreeMap<u32, TokenEvidence> =
                    tokens::file_evidence(postings, term_forms, &mut meter())
                        .unwrap()
                        .into_iter()
                        .collect();
                let expected: BTreeMap<u32, TokenEvidence> = all
                    .iter()
                    .map(|f| (f.position.file_ordinal, evidence(term, f)))
                    .filter(|(_, e)| e.any())
                    .map(|(o, e)| (o, token_evidence(&e)))
                    .collect();
                assert_eq!(found, expected, "{case}: evidence of {:?}", term.text);
                per_term.push(found);
            }
            for file in &all {
                let evidence: Vec<Evidence> = terms.iter().map(|t| evidence(t, file)).collect();
                let preference = query.trait_preference();
                let prior_value = prior(file.traits, preference);
                assert_eq!(
                    engine::prior(file.traits, preference),
                    prior_value,
                    "{case}: prior of {}",
                    file.path
                );
                let rank = module_rank(ranking, file);
                assert_eq!(engine::module_factor(rank), module_factor(rank));
                let ordinal = file.position.file_ordinal;
                let engine_score =
                    engine::score(prior_value, engine::module_factor(rank), &weights, |t| {
                        let tokens = per_term[t].get(&ordinal).copied().unwrap_or_default();
                        let value = engine::evidence(tokens, evidence[t].definition);
                        assert_eq!(value, evidence[t].value(), "{case}: evidence value");
                        value
                    });
                let score = score(&factors, &evidence, prior_value, rank);
                assert_eq!(engine_score, score, "{case}: score of {}", file.path);
                let relevance = relevance(score);
                assert_eq!(engine::relevance(engine_score), relevance);
                let key = order_key(
                    FILE_MATCH,
                    relevance,
                    rank.unwrap_or(MODULE_DEPTH as u32),
                    &file.position,
                );
                assert_eq!(
                    engine::order_key(FILE_MATCH, relevance, rank, file.position),
                    key,
                    "{case}: order key of {}",
                    file.path
                );
                keys.insert(file.position, key);
            }
        }
    }
    // The reference's hits carry the keys the engine's functions give.
    let mut request = request(query, fixtures);
    request.modules = modules.to_vec();
    let results = search(&request);
    for hit in results.hits() {
        assert_eq!(hit.key, keys[&hit.position], "{case}: key of a hit");
    }
    let ranked = results
        .hits()
        .iter()
        .filter(|h| h.module_rank < 100)
        .count();
    (ranked, results.hits().len())
}

#[test]
fn module_factors_and_order_keys_agree_at_and_beyond_the_depth() {
    let position = FilePosition {
        repository_id: repo(1),
        partition: 2,
        file_ordinal: 3,
    };
    for rank in (0..=150).map(Some).chain([None]) {
        assert_eq!(engine::module_factor(rank), module_factor(rank), "{rank:?}");
        let written = rank.map_or(MODULE_DEPTH as u32, |r| r.min(MODULE_DEPTH as u32));
        assert_eq!(
            engine::order_key(FILE_NAME, 1234, rank, position),
            order_key(FILE_NAME, 1234, written, &position)
        );
    }
}

#[test]
fn engine_functions_equal_the_reference_on_the_hand_built_fixtures() {
    use crate::evaluator::{caches, handlers, parsers, retries};
    let cases: Vec<(Vec<Fixture>, Vec<SearchAst>, Vec<ModuleKey>)> = vec![
        (
            retries(),
            vec![
                text("retry budget"),
                or(vec![text("budget"), literal_query("is fine")]),
                and(vec![text("retry"), not(text("budget"))]),
                regex("retr(y|ies)"),
            ],
            vec![],
        ),
        (
            handlers(),
            vec![and(vec![text("handler"), language("go")]), language("go")],
            vec![],
        ),
        (
            parsers(),
            vec![or(vec![text("parser config"), regex("^empty")])],
            vec![module(3, "c"), module(3, "a"), module(3, ".")],
        ),
        (
            caches(),
            vec![text("token cache"), text("cache")],
            vec![module(7, "."), module(6, ".")],
        ),
    ];
    for (i, (fixtures, queries, modules)) in cases.iter().enumerate() {
        for (j, ast) in queries.iter().enumerate() {
            compare(
                fixtures,
                &prepare(ast.clone()),
                modules,
                &format!("fixture {i} query {j}"),
            );
        }
    }
}

const WORDS: &[&str] = &[
    "retry",
    "Retry",
    "RETRY",
    "retrying",
    "preretry",
    "preRetry",
    "budget",
    "token",
    "cache",
    "Parser",
    "parser",
    "parse_header",
    "RetryPolicy",
    "retryPolicy",
    "handling",
    "taTata",
    "café",
];
const SEPARATORS: &[&str] = &[" ", "_", ".", "\n", "", "-", "(", "::"];
const DIRECTORIES: &[&str] = &[
    "src",
    "src/retry",
    "lib/token",
    "tests",
    "vendor",
    "lib/generated",
];
const NAMES: &[&str] = &[
    "retry",
    "plain.retry",
    "Parser",
    "token_cache",
    "x",
    "handler",
];
const KINDS: &[SymbolType] = &[
    SymbolType::Class,
    SymbolType::Struct,
    SymbolType::Function,
    SymbolType::Impl,
    SymbolType::Const,
    SymbolType::Variable,
];
const QUERY_WORDS: &[&str] = &[
    "retry",
    "Retry",
    "RetryPolicy",
    "retryPolicy",
    "budget",
    "token",
    "cache",
    "parser",
    "Parser",
    "parse_header",
    "handling",
    "tata",
    "policy",
    "tests",
    "generated",
    "header",
];

fn random_file(seed: &mut Seed, i: usize) -> FileInput {
    let content: String = (0..1 + seed.next(10))
        .map(|_| format!("{}{}", seed.pick(WORDS), seed.pick(SEPARATORS)))
        .collect();
    let extension = seed.pick(&["rs", "go", "md", "png"]);
    let name = seed.pick(NAMES);
    let path = if seed.next(6) == 0 {
        format!("{name}{i}.{extension}")
    } else {
        format!("{}/{name}{i}.{extension}", seed.pick(DIRECTORIES))
    };
    let mut input = labelled(&path, extension, &content);
    for _ in 0..seed.next(3) {
        let start = seed.next(content.len());
        let start = (0..=start)
            .rev()
            .find(|s| content.is_char_boundary(*s))
            .unwrap();
        input.symbols.push(symbol(
            &input,
            seed.pick(WORDS),
            KINDS[seed.next(KINDS.len())],
            start as u32,
            content.len() as u32,
        ));
    }
    input
}

pub(crate) fn random_corpus(seed: &mut Seed) -> Vec<Fixture> {
    let mut fixtures = vec![];
    for id in 1..=2u64 {
        let partitions = 1 + seed.next(3);
        let mut shards = vec![vec![]; partitions];
        for i in 0..4 + seed.next(10) {
            shards[seed.next(partitions)].push(random_file(seed, i));
        }
        fixtures.extend(repository(id, shards));
    }
    fixtures
}

pub(crate) fn random_words(seed: &mut Seed) -> String {
    (0..1 + seed.next(3))
        .map(|_| seed.pick(QUERY_WORDS))
        .collect::<Vec<_>>()
        .join(" ")
}

fn random_query(seed: &mut Seed) -> SearchAst {
    match seed.next(4) {
        0 => or(vec![text(&random_words(seed)), text(&random_words(seed))]),
        1 => and(vec![
            text(&random_words(seed)),
            not(text(&random_words(seed))),
        ]),
        2 => and(vec![
            text(&random_words(seed)),
            literal_query(seed.pick(QUERY_WORDS)),
        ]),
        _ => text(&random_words(seed)),
    }
}

#[test]
fn engine_functions_equal_the_reference_on_random_corpora() {
    let mut seed = Seed(0x5ea2c4);
    let (mut queries, mut ranked, mut hits) = (0, 0, 0);
    for corpus in 0..24 {
        let fixtures = random_corpus(&mut seed);
        let modules: Vec<ModuleKey> = (0..seed.next(5))
            .map(|_| module(1 + seed.next(2) as u64, seed.pick(DIRECTORIES)))
            .collect();
        for q in 0..8 {
            let ast = random_query(&mut seed);
            let Ok(query) = PreparedQuery::new(ast.clone()) else {
                continue;
            };
            let (r, h) = compare(
                &fixtures,
                &query,
                &modules,
                &format!("corpus {corpus} query {q} {ast:?}"),
            );
            queries += 1;
            ranked += r;
            hits += h;
        }
    }
    assert!(
        queries > 150 && hits > 500 && ranked > 20,
        "{queries} queries, {hits} hits, {ranked} with a module rank"
    );
}
