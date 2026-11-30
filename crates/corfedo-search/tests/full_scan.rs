//! Randomized corpora against a full scan: superindex and shard candidates never exclude a
//! matching file, and results equal the oracle across installs, removals and compactions.
mod common;
use common::reference::substring_oracle as oracle;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::{plan::QueryPlan, registry::Placement, *};
use oracle::*;
use std::collections::{BTreeMap, BTreeSet};

struct Seed(u64);
impl Seed {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as usize % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.next(items.len())]
    }
}

const PIECES: &[&str] = &[
    "a", "b", "c", "d", "A", "B", "_", " ", "\n", "é", "É", "\u{212A}", "ab", "abc", "bcd", "Ab",
    "x", "1", "client", "Client", "αβ",
];
const SYMBOLS: &[&str] = &["Client", "client_io", "ab", "Abc", "é_x", "run", "bcd"];

fn text(seed: &mut Seed) -> String {
    let limit = if seed.next(3) == 0 {
        seed.next(6)
    } else {
        6 + seed.next(120)
    };
    let mut out = String::new();
    while out.len() < limit {
        out.push_str(seed.pick(PIECES));
    }
    while out.len() > limit {
        out.pop();
    }
    out
}

fn corpus(seed: &mut Seed, repository: u64) -> Vec<OracleFile> {
    (0..4 + seed.next(10))
        .map(|i| {
            let dir = seed.pick(&["src", "src/net", "tests", "docs", "é"]);
            let name = seed.pick(&["main", "Client", "client_io", "ab", "x"]);
            let extension = seed.pick(&[".rs", ".RS", ".go", ".md", ""]);
            let content = text(seed);
            // The writer drops declarations with an empty byte range.
            let symbols = if content.is_empty() { 0 } else { seed.next(3) };
            OracleFile {
                path: format!("{dir}/{name}{repository}{i}{extension}"),
                content,
                language: "rust".into(),
                symbols: (0..symbols)
                    .map(|_| {
                        (
                            seed.pick(SYMBOLS).to_owned(),
                            [SymbolKind::Class, SymbolKind::Method][seed.next(2)],
                        )
                    })
                    .collect(),
            }
        })
        .collect()
}

/// A substring of 1–8 bytes at the start, end or inside of `source`, on character boundaries.
fn slice(seed: &mut Seed, source: &str) -> String {
    let bounds: Vec<_> = source
        .char_indices()
        .map(|(i, _)| i)
        .chain([source.len()])
        .collect();
    if bounds.len() < 2 {
        return seed.pick(&["é", "abc", "zzzq"]).to_owned();
    }
    let len = 1 + seed.next(8);
    let end_after = |s: usize| {
        let next = bounds.iter().find(|e| **e > s).unwrap();
        *bounds
            .iter()
            .rev()
            .find(|e| **e <= s + len)
            .unwrap()
            .max(next)
    };
    let (start, end) = match seed.next(3) {
        0 => (0, end_after(0)),
        1 => {
            let end = source.len();
            let start = *bounds
                .iter()
                .find(|s| end - **s <= len.max(3) && **s < end)
                .unwrap_or(&bounds[bounds.len() - 2]);
            (start, end)
        }
        _ => {
            let start = bounds[seed.next(bounds.len() - 1)];
            (start, end_after(start))
        }
    };
    let mut needle = source[start..end].to_owned();
    if seed.next(3) == 0 {
        needle = needle
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
    }
    needle
}

fn case(seed: &mut Seed) -> CaseMode {
    [CaseMode::Auto, CaseMode::Yes, CaseMode::No][seed.next(3)]
}

fn leaf(seed: &mut Seed, inventory: &[&OracleFile]) -> SearchAst {
    let file = inventory[seed.next(inventory.len())];
    match seed.next(12) {
        0..=2 => SearchAst::Literal {
            text: slice(seed, &file.content),
            field: None,
            case_mode: case(seed),
        },
        3 | 4 => {
            let a = regex::escape(&slice(seed, &file.content));
            let b = regex::escape(&slice(seed, &file.content));
            SearchAst::Regex {
                pattern: match seed.next(4) {
                    0 => a,
                    1 => format!("{a}.?{b}"),
                    2 => format!("(?i:{a})"),
                    _ => format!("{a}|{b}"),
                },
                field: None,
                case_mode: [CaseMode::Yes, CaseMode::No][seed.next(2)],
            }
        }
        5 => {
            let name = file
                .symbols
                .first()
                .map_or_else(|| seed.pick(SYMBOLS).to_owned(), |s| s.0.clone());
            let text = slice(seed, &name);
            if seed.next(2) == 0 {
                SearchAst::Literal {
                    text,
                    field: Some(Field::SymbolName),
                    case_mode: case(seed),
                }
            } else {
                SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Contains {
                    text,
                    case_mode: case(seed),
                }))
            }
        }
        6 => SearchAst::Literal {
            text: slice(seed, &file.path),
            field: Some(Field::Path),
            case_mode: case(seed),
        },
        7 => SearchAst::Literal {
            text: slice(seed, file.path.rsplit('/').next().unwrap()),
            field: Some(Field::Filename),
            case_mode: case(seed),
        },
        8 => SearchAst::Literal {
            text: seed.pick(&["rs", "RS", "go", "md"]).into(),
            field: Some(Field::Extension),
            case_mode: case(seed),
        },
        9 => SearchAst::Filter(FilterAst::PathGlob(
            seed.pick(&["src/**/*.rs", "**/*.md", "tests/*", "*.go", "src/*", "é/**"])
                .into(),
        )),
        10 => SearchAst::Filter(FilterAst::PathRegex(
            seed.pick(&["^src/", r"\.rs$", "(?i)client", "net/c", "é/x"])
                .into(),
        )),
        _ => SearchAst::Regex {
            pattern: seed
                .pick(&["^src/net", "(?i)CLIENT_io", r"ab\d+\.go$", "/x"])
                .into(),
            field: Some(Field::Path),
            case_mode: [CaseMode::Yes, CaseMode::No][seed.next(2)],
        },
    }
}

fn query(seed: &mut Seed, inventory: &[&OracleFile]) -> SearchAst {
    let a = leaf(seed, inventory);
    let b = leaf(seed, inventory);
    let c = leaf(seed, inventory);
    match seed.next(5) {
        0 => a,
        1 => SearchAst::And(vec![a, b]),
        2 => SearchAst::Or(vec![a, b]),
        3 => SearchAst::And(vec![a, SearchAst::Not(Box::new(b))]),
        _ => SearchAst::Or(vec![SearchAst::And(vec![a, b]), c]),
    }
}

struct Build {
    files: Vec<OracleFile>,
    fixtures: Vec<(Fixture, u64)>,
}

fn build(seed: &mut Seed, repository: u64, build: u128, revision: u64) -> Build {
    let files = corpus(seed, repository);
    let partitions = 1 + seed.next(3) as u32;
    let fixtures = (0..partitions)
        .map(|partition| {
            let inputs = files
                .iter()
                .enumerate()
                .filter(|(i, _)| *i as u32 % partitions == partition)
                .map(|(_, o)| {
                    let mut input = file(&o.path, &o.content);
                    for (name, kind) in &o.symbols {
                        let kind = match kind {
                            SymbolKind::Class => SymbolType::Class,
                            _ => SymbolType::Method,
                        };
                        input.symbols.push(symbol(
                            &input,
                            name,
                            kind,
                            0,
                            input.content.len() as u32,
                        ));
                    }
                    input
                })
                .collect();
            (
                fixture(identity(repository, build), partition, partitions, inputs),
                revision,
            )
        })
        .collect();
    Build { files, fixtures }
}

/// Publishes `builds` as the desired set and installs the fixtures assigned at `revision`.
fn publish(engine: &SearchEngine, builds: &BTreeMap<u64, Build>, revision: u64) {
    let all = builds.values().flat_map(|b| &b.fixtures);
    let tokens = engine
        .registry()
        .set_desired(
            tenant(),
            PlacementSnapshotRevision::new(revision).unwrap(),
            all.clone()
                .map(|(f, assigned)| Placement {
                    artifact: f.reference.clone(),
                    assignment_revision: AssignmentRevision::new(*assigned).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    let readers: BTreeMap<_, _> = all
        .filter(|(_, assigned)| *assigned == revision)
        .map(|(f, _)| (f.reference.id(), f.reader.clone()))
        .collect();
    let shards = tokens
        .into_iter()
        .filter_map(|token| {
            let reader = readers.get(&token.artifact.id())?.clone();
            Some((token, registry::PreparedShard::new(reader)))
        })
        .collect();
    for result in engine.registry().install_batch(tenant(), shards) {
        result.unwrap();
    }
}

type Expected = BTreeMap<(RepositoryId, String), Option<Vec<(u64, u64)>>>;

/// Returns the number of shards the superindex excluded.
fn check(engine: &SearchEngine, builds: &BTreeMap<u64, Build>, seed: &mut Seed) -> usize {
    let inventory: Vec<_> = builds.values().flat_map(|b| &b.files).collect();
    let snapshot = engine.registry().snapshot(tenant());
    assert_eq!(
        snapshot.superindex().len(),
        snapshot.active().flat_map(|(_, shards)| shards).count()
    );
    let mut excluded = 0;
    for _ in 0..120 {
        let query = query(seed, &inventory);
        let Ok(plan) = QueryPlan::new(query.clone()) else {
            continue;
        };
        let mut expected = Expected::new();
        for (repository, build) in builds {
            for o in &build.files {
                let m = evaluate(&query, o);
                if m.matched {
                    expected.insert((repo(*repository), o.path.clone()), m.ranges);
                }
            }
        }
        let mut meter =
            WorkMeter::new(ExecutionBudget::default(), WorkCancellation::default()).unwrap();
        let shards = plan
            .candidate_shards(snapshot.superindex(), &mut meter)
            .unwrap();
        for loaded in snapshot.active().flat_map(|(_, shards)| shards) {
            let repository = loaded.reference().content().repository_id;
            let matching = (0..loaded.reader.file_count())
                .any(|i| expected.contains_key(&(repository, loaded.reader.file(i).path().into())));
            if shards.contains(loaded.ordinal) {
                continue;
            }
            assert!(!matching, "{query:?} excluded a matching shard");
            excluded += 1;
        }
        let mut request = request(engine, query.clone());
        request.options.page_size = 1000;
        request.options.snippet_bytes = 0;
        request.options.max_ranges_per_hit = 3;
        let page = engine
            .search(None, request, Cancellation::default())
            .unwrap();
        assert!(page.execution.complete(), "{query:?} {:?}", page.execution);
        assert!(page.next.is_none());
        let found: BTreeSet<_> = files(&page)
            .into_iter()
            .map(|f| (f.file.build.repository_id, f.file.path.as_str().to_owned()))
            .collect();
        assert_eq!(
            found,
            expected.keys().cloned().collect::<BTreeSet<_>>(),
            "{query:?}"
        );
        // Each hit's ranges are those the reference renders, three of them kept by tier when
        // more exist; a hit without ranges has no content match.
        let prepared = corfedo_query::PreparedQuery::new(query.clone()).unwrap();
        for f in files(&page) {
            let position = f.rank.identity.file;
            let shard = snapshot
                .active()
                .flat_map(|(_, shards)| shards)
                .find(|s| shard_position(s) == (position.repository_id, position.partition))
                .unwrap();
            let golden = reference_ranges(&prepared, &shard.reader, position.file_ordinal);
            match &f.content_match {
                None => assert!(golden.is_empty(), "{query:?}"),
                Some(c) => {
                    let kept: Vec<_> = c.ranges.iter().map(|r| (r.start(), r.end())).collect();
                    assert_eq!(
                        kept,
                        reference::kept_ranges(&shard.reader, position.file_ordinal, &golden, 3),
                        "{query:?} {golden:?}"
                    );
                    assert_eq!(c.ranges_truncated, golden.len() > 3, "{query:?}");
                }
            }
        }
    }
    excluded
}

/// The repository and partition of a loaded shard.
fn shard_position(shard: &corfedo_search::registry::LoadedShard) -> (RepositoryId, u32) {
    (
        shard.reference().content().repository_id,
        shard.reference().partition().unwrap().ordinal(),
    )
}

/// The ranges the reference renders for the file at `ordinal` of `reader`, a hit of `query`.
fn reference_ranges(
    query: &PreparedQuery,
    reader: &corfedo_shard::ShardReader,
    ordinal: u32,
) -> Vec<(u64, u64)> {
    reference::ranges(
        query,
        reader,
        ordinal,
        SearchOptions::default().max_file_bytes,
    )
}

#[test]
fn random_corpora_match_a_full_scan_across_installs_removals_and_compactions() {
    let mut seed = Seed(0x05f0_5ca1);
    let engine = SearchEngine::new();
    let mut builds: BTreeMap<u64, Build> = (1..=4)
        .map(|r| (r, build(&mut seed, r, u128::from(r), 1)))
        .collect();
    publish(&engine, &builds, 1);
    let mut excluded = check(&engine, &builds, &mut seed);

    builds.remove(&3);
    builds.insert(1, build(&mut seed, 1, 11, 2));
    publish(&engine, &builds, 2);
    assert!(
        engine
            .registry()
            .snapshot(tenant())
            .superindex()
            .has_removed_ordinals()
    );
    excluded += check(&engine, &builds, &mut seed);

    engine.registry().compact(tenant()).unwrap();
    assert_eq!(
        engine
            .registry()
            .snapshot(tenant())
            .superindex()
            .segment_count(),
        1
    );
    excluded += check(&engine, &builds, &mut seed);

    builds.remove(&4);
    builds.insert(3, build(&mut seed, 3, 13, 3));
    builds.insert(2, build(&mut seed, 2, 12, 3));
    publish(&engine, &builds, 3);
    excluded += check(&engine, &builds, &mut seed);

    engine.registry().compact(tenant()).unwrap();
    let snapshot = engine.registry().snapshot(tenant());
    let live: BTreeSet<_> = snapshot
        .active()
        .flat_map(|(_, shards)| shards)
        .map(|s| s.reference().id())
        .collect();
    let slots: BTreeSet<_> = snapshot
        .superindex()
        .slots()
        .iter()
        .flatten()
        .copied()
        .collect();
    assert_eq!(slots, live, "removed shards never appear after compaction");
    excluded += check(&engine, &builds, &mut seed);
    assert!(excluded > 100, "{excluded} shards excluded");
}
