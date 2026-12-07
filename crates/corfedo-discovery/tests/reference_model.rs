//! The reference model of a module ranking across nodes. On random corpora whose pinned builds
//! are split over 2, 3 and 5 nodes, some of which also hold builds the search does not pin
//! (another build of a pinned repository, chosen by its greater assignment revision, and builds
//! of other repositories whose names and modules match the texts), the summed statistics parts,
//! the candidates scored with the sum and their cut give the modules and the bits of the scores
//! of one node that holds exactly the pinned builds, and of one node that also holds every other
//! build.
mod common;
use common::*;
use corfedo_discovery::{index::DiscoverySnapshot, *};
use corfedo_model::*;
use corfedo_module_extract::ModuleMetadata;
use corfedo_shard::ShardReader;
use std::sync::Arc;

const WORDS: &[&str] = &[
    "parser", "lexer", "token", "cache", "router", "stream", "codec", "pool", "retry", "budget",
    "grammar", "handler",
];
const OWNERS: &[&str] = &["acme", "beta", "parser", "stream"];
const CATEGORIES: &[&str] = &["source", "source", "source", "tests", "examples"];

/// A linear congruential generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 = (self.0)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.next(items.len())]
    }
}

/// Up to 40 random modules of repository `id`, or, now and then, the modules of `twin` again so
/// that their scores tie.
fn modules(rng: &mut Rng, id: u64, twin: Option<&[ModuleMetadata]>) -> Vec<ModuleMetadata> {
    if let Some(twin) = twin.filter(|_| rng.next(4) == 0) {
        return (twin.iter().cloned())
            .map(|mut m| {
                m.identity.repository_id = repo(id);
                m
            })
            .collect();
    }
    (0..1 + rng.next(40))
        .map(|k| {
            let mut m = module(
                id,
                &format!("src/m{k:02}"),
                rng.pick(WORDS),
                rng.next(1001) as u32,
            );
            m.identifiers = (0..1 + rng.next(3))
                .map(|_| (rng.pick(WORDS).into(), 1 + rng.next(5) as u32))
                .collect();
            if rng.next(3) == 0 {
                m.filenames.push(rng.pick(WORDS).into());
            }
            if rng.next(4) == 0 {
                m.import_terms.push(rng.pick(WORDS).into());
            }
            m.category = rng.pick(CATEGORIES).into();
            m
        })
        .collect()
}

/// A repository name of an owner and one or two words.
fn name(rng: &mut Rng) -> String {
    let owner = rng.pick(OWNERS);
    let leaf = rng.pick(WORDS);
    if rng.next(3) == 0 {
        format!("{owner}/{leaf}-{}", rng.pick(WORDS))
    } else {
        format!("{owner}/{leaf}")
    }
}

/// A corpus: the pinned builds' partition 0s, and the others, each with the assignment revision
/// it is loaded at.
struct Corpus {
    pinned: Vec<(BuildPin, Arc<ShardReader>)>,
    /// Another build of a pinned repository, at a greater assignment revision.
    newer: Vec<(BuildPin, Arc<ShardReader>)>,
    /// Builds of repositories that are not pinned.
    unrelated: Vec<(BuildPin, Arc<ShardReader>)>,
}

fn corpus(rng: &mut Rng) -> Corpus {
    let built = |id: u64, build: u128, twin: Option<&[ModuleMetadata]>, rng: &mut Rng| {
        let modules = modules(rng, id, twin);
        let reader = partition_zero(id, build, &name(rng), &modules);
        ((BuildPin::from(&content(id, build)), reader), modules)
    };
    let mut pinned = vec![];
    let mut last: Option<Vec<ModuleMetadata>> = None;
    for id in 1..=6 + rng.next(7) as u64 {
        let (build, modules) = built(id, u128::from(id) * 10, last.as_deref(), rng);
        pinned.push(build);
        last = Some(modules);
    }
    let newer = (pinned.iter())
        .filter(|_| rng.next(2) == 0)
        .map(|(pin, _)| pin.repository_id.get())
        .collect::<Vec<_>>()
        .into_iter()
        .map(|id| built(id, u128::from(id) * 10 + 1, None, rng).0)
        .collect();
    let unrelated = (101..=102 + rng.next(3) as u64)
        .map(|id| built(id, u128::from(id) * 10, last.as_deref(), rng).0)
        .collect();
    Corpus {
        pinned,
        newer,
        unrelated,
    }
}

/// An index of `builds` at their assignment revisions, merged into one segment when `merge`.
fn node(builds: &[(u64, Arc<ShardReader>)], merge: bool) -> DiscoverySnapshot {
    let index = loaded(builds);
    if merge && index.segment_count() > 1 {
        compacted(&index)
    } else {
        index
    }
}

/// Random texts of one to four words and owners, half of them with a test preference.
fn texts(rng: &mut Rng) -> Vec<(String, bool)> {
    (0..24)
        .map(|_| {
            let words: Vec<&str> = (0..1 + rng.next(4))
                .map(|_| {
                    if rng.next(4) == 0 {
                        rng.pick(OWNERS)
                    } else {
                        rng.pick(WORDS)
                    }
                })
                .collect();
            (words.join(" "), rng.next(2) == 0)
        })
        .collect()
}

fn rank(
    index: &DiscoverySnapshot,
    pins: &[BuildPin],
    query: &ModuleQuery,
) -> Vec<(ModuleKey, u32)> {
    scored(
        index
            .pinned(tenant(), pins)
            .unwrap()
            .rank(query, &mut meter(1 << 30)),
    )
}

/// The ranking of `query` across `nodes`, each with the builds it pins.
fn across(
    nodes: &[(DiscoverySnapshot, Vec<BuildPin>)],
    query: &ModuleQuery,
) -> Vec<(ModuleKey, u32)> {
    let mut sum = ModuleStatistics::empty(query);
    for (index, pins) in nodes {
        let part = (index.pinned(tenant(), pins).unwrap())
            .statistics(query, &mut meter(1 << 30))
            .unwrap();
        sum.add(&part).unwrap();
    }
    let mut candidates = vec![];
    for (index, pins) in nodes {
        let mine = (index.pinned(tenant(), pins).unwrap())
            .candidates(query, &sum, &mut meter(1 << 30))
            .unwrap()
            .unwrap();
        assert!(mine.len() <= MODULE_DEPTH);
        candidates.extend(mine);
    }
    exact(&cut_modules(candidates))
}

#[test]
fn rounds_across_nodes_with_other_builds_give_the_ranking_of_one_node() {
    let (mut ranked, mut full, mut named, mut influenced) = (0, 0, 0, 0);
    for seed in 1..=5u64 {
        let mut rng = Rng(seed);
        let corpus = corpus(&mut rng);
        let pins: Vec<BuildPin> = corpus.pinned.iter().map(|(pin, _)| *pin).collect();
        let at = |r: u64, builds: &[(BuildPin, Arc<ShardReader>)]| {
            (builds.iter())
                .map(|(_, reader)| (r, reader.clone()))
                .collect::<Vec<_>>()
        };
        let exact_node = node(&at(1, &corpus.pinned), rng.next(2) == 0);
        let mut everything = at(1, &corpus.pinned);
        everything.extend(at(2, &corpus.newer));
        everything.extend(at(1, &corpus.unrelated));
        let wide = node(&everything, true);
        // The chosen builds of the pinned repositories, some of them newer than the pins.
        let chosen: Vec<BuildPin> = (wide.builds().into_iter())
            .filter(|b| pins.iter().any(|p| p.repository_id == b.repository_id))
            .collect();
        let splits: Vec<Vec<(DiscoverySnapshot, Vec<BuildPin>)>> = [2, 3, 5]
            .into_iter()
            .map(|n| {
                // Pinned builds go round the nodes first so that each node pins one.
                let mut owners: Vec<usize> = (0..pins.len())
                    .map(|i| if i < n { i } else { rng.next(n) })
                    .collect();
                owners.rotate_left(rng.next(pins.len()));
                (0..n)
                    .map(|k| {
                        let mine: Vec<usize> =
                            (0..pins.len()).filter(|i| owners[*i] == k).collect();
                        let mut builds: Vec<(u64, Arc<ShardReader>)> = (mine.iter())
                            .map(|i| (1, corpus.pinned[*i].1.clone()))
                            .collect();
                        for (pin, reader) in &corpus.newer {
                            let own = mine
                                .iter()
                                .any(|i| pins[*i].repository_id == pin.repository_id);
                            if own || rng.next(3) == 0 {
                                builds.push((2, reader.clone()));
                            }
                        }
                        for (_, reader) in &corpus.unrelated {
                            if rng.next(2) == 0 {
                                builds.push((1, reader.clone()));
                            }
                        }
                        let index = node(&builds, rng.next(2) == 0);
                        (index, mine.iter().map(|i| pins[*i]).collect())
                    })
                    .collect()
            })
            .collect();
        for (text, prefer_tests) in texts(&mut rng) {
            let query = ModuleQuery::new(&text, prefer_tests);
            let want = rank(&exact_node, &pins, &query);
            assert_eq!(rank(&wide, &pins, &query), want, "seed {seed}: {text}");
            for nodes in &splits {
                assert_eq!(
                    across(nodes, &query),
                    want,
                    "seed {seed}, {} nodes: {text}",
                    nodes.len()
                );
            }
            ranked += usize::from(!want.is_empty());
            full += usize::from(want.len() == MODULE_DEPTH);
            let statistics = (exact_node.pinned(tenant(), &pins).unwrap())
                .statistics(&query, &mut meter(1 << 30))
                .unwrap();
            named += usize::from(!statistics.names.is_empty());
            influenced += usize::from(rank(&wide, &chosen, &query) != want);
        }
    }
    // The texts rank modules, fill the cut, name pinned repositories, and the builds that are
    // not pinned would change the ranking if it read them.
    assert!(ranked >= 100, "{ranked}");
    assert!(full >= 20, "{full}");
    assert!(named >= 10, "{named}");
    assert!(influenced >= 20, "{influenced}");
}
