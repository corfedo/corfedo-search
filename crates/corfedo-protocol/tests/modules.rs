//! The module ranking rounds on the wire: statistics parts and their checks, the module order
//! key, a supplied ranking's bounds and the bounds of a rank request.
use corfedo_discovery as d;
use corfedo_model as m;
use corfedo_protocol::{
    MAX_MESSAGE_BYTES, MAX_RANKED_MODULES, MODULE_RANKING_REVISION, engine as p, serving,
};
use corfedo_search as s;
use prost::Message;
use sha2::Digest;
#[allow(dead_code)]
#[path = "support/corpus.rs"]
mod corpus;

fn repo(id: u64) -> m::RepositoryId {
    m::RepositoryId::new(id).unwrap()
}

const TEXT: &str = "retry budget";

fn text_query(text: &str) -> p::SearchAst {
    p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode { text: text.into() })),
    }
}

fn module_query(text: &str) -> d::ModuleQuery {
    d::ModuleQuery::new(text, false)
}

/// Statistics of `query`'s terms, with two name matches.
fn statistics(query: &d::ModuleQuery) -> d::ModuleStatistics {
    d::ModuleStatistics {
        modules: 1_204_311,
        field_tokens: [48_120_774, 9_310_552, 131_027_118, 22_806_431],
        document_frequencies: (0..query.terms().len() as u64)
            .map(|t| [9_812 + t, 1_377, 40_219, t])
            .collect(),
        names: vec![
            d::NameMatch {
                repository_id: repo(17),
                namespace: "acme".into(),
                leaf: true,
                covered: 1,
            },
            d::NameMatch {
                repository_id: repo(4_093),
                namespace: "acme/платформа".into(),
                leaf: false,
                covered: 2,
            },
        ],
    }
}

fn rank_request(parts: Vec<p::ModuleStatisticsPart>) -> p::RankModulesRequest {
    p::RankModulesRequest {
        scope: Some(p::ReadScope {
            tenant_id: corpus::uuid(corpus::TENANT),
            repository_ids: vec![u64::MAX],
        }),
        query: Some(text_query(TEXT)),
        budget: Some(m::ExecutionBudget::default().into()),
        builds: Some(corpus::pins([corpus::pin()])),
        statistics: parts,
    }
}

/// The digest of a query's terms is the SHA-256 of each term's length in 4 bytes, big-endian,
/// followed by its bytes; it differs for other terms and for the same terms in another order.
#[test]
fn the_terms_digest_names_the_ordered_terms() {
    let query = module_query("retry budget session");
    assert_eq!(query.terms().len(), 3, "{:?}", query.terms());
    let mut expected = sha2::Sha256::new();
    for term in query.terms() {
        expected.update((term.len() as u32).to_be_bytes());
        expected.update(term.as_bytes());
    }
    let digest = serving::terms_digest(&query);
    assert_eq!(digest, expected.finalize().to_vec());
    assert_eq!(digest.len(), 32);
    assert_eq!(
        digest,
        serving::terms_digest(&module_query("retry budget session"))
    );
    assert_ne!(
        digest,
        serving::terms_digest(&module_query("session retry budget"))
    );
    assert_ne!(digest, serving::terms_digest(&module_query("retry budget")));
    // A query without terms has the digest of no bytes.
    assert_eq!(
        serving::terms_digest(&module_query("")),
        sha2::Sha256::digest(b"").to_vec()
    );
}

/// A part round trips through the wire with the node's revision and the terms digest; a part
/// of another revision, digest, shape or term count, with an invalid name match or name matches
/// out of order, or with a document frequency over the module count or its field's token sum,
/// is invalid.
#[test]
fn a_statistics_part_round_trips_and_rejects_other_parts() {
    let query = module_query(TEXT);
    let part = statistics(&query);
    let wire = serving::statistics_part(&part, &query);
    assert_eq!(wire.revision, MODULE_RANKING_REVISION);
    assert_eq!(wire.terms_digest, serving::terms_digest(&query));
    let decoded = p::ModuleStatisticsPart::decode(wire.encode_to_vec().as_slice()).unwrap();
    assert_eq!(decoded, wire);
    assert_eq!(
        serving::statistics_from_part(&decoded, &query).unwrap(),
        part
    );
    let rejected = |change: &dyn Fn(&mut p::ModuleStatisticsPart)| {
        let mut other = wire.clone();
        change(&mut other);
        serving::statistics_from_part(&other, &query).is_err()
    };
    assert!(rejected(&|w| w.revision += 1));
    assert!(rejected(&|w| w.revision = 0));
    assert!(rejected(&|w| {
        w.terms_digest = serving::terms_digest(&module_query("retry session"));
    }));
    assert!(rejected(&|w| w.terms_digest.clear()));
    assert!(rejected(&|w| {
        w.field_tokens.pop();
    }));
    assert!(rejected(&|w| w.field_tokens.push(1)));
    assert!(rejected(&|w| {
        w.document_frequencies.pop();
    }));
    // Whole terms too many or too few, with the query's digest.
    assert!(rejected(&|w| w.document_frequencies.extend([0; 4])));
    assert!(rejected(&|w| w.document_frequencies.truncate(4)));
    assert!(rejected(&|w| w.names[0].repository_id = 0));
    assert!(rejected(&|w| w.names[0].namespace = "n".repeat(257)));
    assert!(!rejected(&|w| w.names[0].namespace = "n".repeat(256)));
    // Name matches in strictly ascending repository order, each covering 1 to 2 terms.
    assert!(rejected(&|w| w.names.reverse()));
    assert!(rejected(
        &|w| w.names[1].repository_id = w.names[0].repository_id
    ));
    assert!(rejected(&|w| w.names[0].covered = 0));
    assert!(rejected(&|w| w.names[1].covered = 3));
    // A document frequency over the module count or its field's token sum; the second term's
    // in the fourth field is 1.
    assert!(rejected(&|w| w.document_frequencies[2] = w.modules + 1));
    assert!(rejected(&|w| w.field_tokens[3] = 0));
    // A part of a query without terms has none.
    let empty = module_query("");
    let none = serving::statistics_part(&d::ModuleStatistics::empty(&empty), &empty);
    assert!(none.document_frequencies.is_empty());
    assert!(serving::statistics_from_part(&none, &query).is_err());
    assert_eq!(
        serving::statistics_from_part(&none, &empty).unwrap(),
        d::ModuleStatistics::empty(&empty)
    );
}

/// The wire part of [`statistics`] whose name matches are of repositories `k × 10,000` on.
fn wire_part(query: &d::ModuleQuery, k: u64) -> p::ModuleStatisticsPart {
    let mut part = statistics(query);
    for name in &mut part.names {
        name.repository_id = repo(name.repository_id.get() + k * 10_000);
    }
    serving::statistics_part(&part, query)
}

/// A rank request sums its parts with the library's checks; it rejects a part of another
/// revision, digest or term count, a document frequency over the part's module count or its
/// field's token sum, name matches out of repository order or with a `covered` outside 1 to the
/// term count, a repository named in two parts and a sum that overflows.
#[test]
fn a_rank_request_sums_its_parts_of_one_query() {
    let query = module_query(TEXT);
    let part = wire_part(&query, 0);
    let (search, ranked, sum) =
        serving::rank_modules_request(&rank_request(vec![part.clone(), wire_part(&query, 1)]))
            .unwrap();
    assert_eq!(ranked, query);
    assert_eq!(search.builds.len(), 1);
    assert_eq!(search.after, None);
    assert_eq!(sum.modules, 2 * statistics(&query).modules);
    assert_eq!(sum.document_frequencies.len(), query.terms().len());
    assert_eq!(sum.document_frequencies[1][2], 2 * 40_219);
    assert_eq!(sum.names.len(), 4);
    let (_, _, none) = serving::rank_modules_request(&rank_request(vec![])).unwrap();
    assert_eq!(none, d::ModuleStatistics::empty(&query));
    let invalid = |change: &dyn Fn(&mut p::ModuleStatisticsPart)| {
        let mut other = wire_part(&query, 1);
        change(&mut other);
        let request = rank_request(vec![part.clone(), other]);
        matches!(
            serving::rank_modules_request(&request),
            Err(corfedo_protocol::mapping::MappingError::Invalid(_))
        )
    };
    assert!(!invalid(&|_| {}));
    assert!(invalid(&|w| w.revision += 1));
    assert!(invalid(&|w| {
        w.terms_digest = serving::terms_digest(&module_query("retry"));
    }));
    assert!(invalid(&|w| w.document_frequencies.truncate(4)));
    assert!(invalid(&|w| w.document_frequencies[0] = w.modules + 1));
    assert!(invalid(&|w| w.modules = u64::MAX));
    assert!(invalid(&|w| w.field_tokens[3] = u64::MAX));
    assert!(!invalid(&|w| w.document_frequencies[0] = w.modules));
    // The second term's document frequency in the fourth field is 1.
    assert!(invalid(&|w| w.field_tokens[3] = 0));
    assert!(!invalid(&|w| w.field_tokens[3] = 1));
    // Name matches in strictly ascending repository order, each covering 1 to 2 terms, and no
    // repository in two parts.
    assert!(invalid(&|w| w.names.reverse()));
    assert!(invalid(
        &|w| w.names[1].repository_id = w.names[0].repository_id
    ));
    assert!(invalid(&|w| w.names[0].covered = 0));
    assert!(invalid(&|w| w.names[0].covered = 3));
    assert!(!invalid(&|w| w.names[0].covered = 2));
    assert!(invalid(&|w| w.names[0].repository_id = 17));
    assert!(!invalid(&|w| w.names[0].repository_id = 18));
    // A query the engine does not run is a query error, as in Search.
    let mut request = rank_request(vec![]);
    request.query = Some(text_query("a"));
    assert!(matches!(
        serving::rank_modules_request(&request),
        Err(corfedo_protocol::mapping::MappingError::Query(_))
    ));
}

/// A rank request is rejected with the error of its first rejected part: a part that names a
/// repository an earlier part names before a later part of another revision, and a part of
/// another revision before a later part that names a repository an earlier part names or
/// overflows the sum.
#[test]
fn a_rank_request_answers_the_error_of_its_first_rejected_part() {
    let query = module_query(TEXT);
    let error = |parts: Vec<p::ModuleStatisticsPart>| match serving::rank_modules_request(
        &rank_request(parts),
    ) {
        Err(corfedo_protocol::mapping::MappingError::Invalid(reason)) => reason,
        other => panic!("{other:?}"),
    };
    let mut revision = wire_part(&query, 2);
    revision.revision += 1;
    // Two parts of more than half the most modules overflow the sum.
    let half = |k: u64| {
        let mut part = wire_part(&query, k);
        part.modules = u64::MAX / 2 + 1;
        part
    };
    let first = wire_part(&query, 0);
    assert_eq!(
        error(vec![first.clone(), first.clone(), revision.clone()]),
        "module statistics names"
    );
    assert_eq!(
        error(vec![first.clone(), revision.clone(), first]),
        "module ranking revision"
    );
    assert_eq!(error(vec![half(3), half(3)]), "module statistics names");
    assert_eq!(error(vec![half(3), half(4)]), "module statistics sum");
    assert_eq!(
        error(vec![half(3), revision, half(4)]),
        "module ranking revision"
    );
}

/// The parts of a rank request together name at most 10,000 repositories, the most a search
/// pins over all its groups: two parts of 5,000 name matches each are valid, and one match more
/// in either is invalid.
#[test]
fn the_parts_of_a_rank_request_name_at_most_the_pins_of_a_search() {
    let query = module_query(TEXT);
    let named = |ids: std::ops::Range<u64>| {
        let mut part = statistics(&query);
        part.names = ids
            .map(|id| d::NameMatch {
                repository_id: repo(id),
                namespace: "acme".into(),
                leaf: true,
                covered: 1,
            })
            .collect();
        serving::statistics_part(&part, &query)
    };
    let half = s::MAX_SCOPE_REPOSITORIES as u64 / 2;
    let full = rank_request(vec![named(1..1 + half), named(1 + half..1 + 2 * half)]);
    let (_, _, sum) = serving::rank_modules_request(&full).unwrap();
    assert_eq!(sum.names.len(), s::MAX_SCOPE_REPOSITORIES);
    for over in [
        rank_request(vec![named(1..2 + half), named(2 + half..2 + 2 * half)]),
        rank_request(vec![named(1..1 + half), named(1 + half..2 + 2 * half)]),
    ] {
        assert!(matches!(
            serving::rank_modules_request(&over),
            Err(corfedo_protocol::mapping::MappingError::Invalid(
                "module name matches"
            ))
        ));
    }
}

/// A rank request takes at most 10,000 parts, the most groups of a search, which has at most one
/// group per pinned repository: 10,000 parts are summed and one part more is invalid.
#[test]
fn a_rank_request_takes_at_most_a_part_per_pinned_repository() {
    let query = module_query(TEXT);
    let mut unnamed = statistics(&query);
    unnamed.names.clear();
    let parts = vec![serving::statistics_part(&unnamed, &query); s::MAX_SCOPE_REPOSITORIES + 1];
    let (_, _, sum) = serving::rank_modules_request(&rank_request(parts[1..].to_vec())).unwrap();
    assert_eq!(
        sum.modules,
        s::MAX_SCOPE_REPOSITORIES as u64 * unnamed.modules
    );
    assert!(matches!(
        serving::rank_modules_request(&rank_request(parts)),
        Err(corfedo_protocol::mapping::MappingError::Invalid(
            "module statistics parts"
        ))
    ));
}

/// A rank request of the largest honest parts, as many as fit the message limit, is summed:
/// parts with 128 terms, the name matches of 10,000 pinned repositories over all parts (the most
/// a rank request takes), each with a namespace of 254 bytes, and the scope and pins of those
/// repositories. A node holds at most 16,384 shard placements of at most 100,000 files each, so a
/// part's module count and document frequencies are below 2^35; each token sum is the most that
/// 10,000 parts sum without overflow.
#[test]
fn a_rank_request_of_the_largest_parts_a_message_holds_is_summed() {
    let modules = (1u64 << 35) - 1;
    let repositories = s::MAX_SCOPE_REPOSITORIES as u64;
    let tokens = u64::MAX / repositories;
    let terms = 128;
    // Repository IDs in ascending order, each of the longest encoding.
    let id = |i: u64| u64::MAX - repositories + 1 + i;
    let words: Vec<String> = (0..terms as u8)
        .map(|t| format!("{}{}q", (b'a' + t / 26) as char, (b'a' + t % 26) as char))
        .collect();
    let pin = |i: u64| p::BuildPin {
        repository_id: id(i),
        build: Some(p::BuildAttemptIdentity {
            build_id: vec![0xff; 16].into(),
            attempt: u32::MAX,
        }),
    };
    let mut request = p::RankModulesRequest {
        scope: Some(p::ReadScope {
            tenant_id: corpus::uuid(corpus::TENANT),
            repository_ids: (0..repositories).map(id).collect(),
        }),
        query: Some(text_query(&words.join(" "))),
        budget: Some(m::ExecutionBudget::default().into()),
        builds: Some(corpus::pins((0..repositories).map(pin))),
        statistics: vec![],
    };
    let (_, query, _) = serving::rank_modules_request(&request).unwrap();
    assert_eq!(query.terms().len(), terms, "{:?}", query.terms());
    let digest = serving::terms_digest(&query);
    let per_part = repositories.div_ceil(256);
    let part = |k: u64| p::ModuleStatisticsPart {
        revision: MODULE_RANKING_REVISION,
        terms_digest: digest.clone(),
        modules,
        field_tokens: vec![tokens; 4],
        document_frequencies: vec![modules; 4 * terms],
        names: ((k * per_part).min(repositories)..((k + 1) * per_part).min(repositories))
            .map(|i| p::RepositoryNameMatch {
                repository_id: id(i),
                namespace: "n".repeat(254),
                leaf: true,
                covered: terms as u32,
            })
            .collect(),
    };
    // Parts are added while the request fits: each takes its field key, its length and its
    // bytes.
    let mut size = request.encoded_len();
    loop {
        let next = part(request.statistics.len() as u64);
        let length = next.encoded_len();
        let added = 1 + prost::length_delimiter_len(length) + length;
        if size + added > MAX_MESSAGE_BYTES {
            break;
        }
        size += added;
        request.statistics.push(next);
    }
    assert_eq!(request.encoded_len(), size);
    let count = request.statistics.len();
    assert_eq!(
        request
            .statistics
            .iter()
            .map(|p| p.names.len())
            .sum::<usize>(),
        repositories as usize
    );
    let (_, _, sum) = serving::rank_modules_request(&request).unwrap();
    assert_eq!(sum.modules, count as u64 * modules);
    assert_eq!(sum.names.len(), repositories as usize);
    println!("{count} parts, request {size} bytes of {MAX_MESSAGE_BYTES}");
}

/// A deterministic generator of pseudo-random numbers.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn ranked(score: f32, repository: u64, directory: &str) -> d::RankedModule {
    d::RankedModule {
        key: d::ModuleKey {
            repository_id: repo(repository),
            directory: directory.into(),
        },
        score,
    }
}

/// Module order keys compare, as unsigned bytes, in rank order and decode to the module and its
/// score's bits, for random modules and for equal, adjacent and signed zero scores, equal scores
/// of other repositories and directories, a directory that is a prefix of another and non-ASCII
/// directories.
#[test]
fn module_order_keys_compare_as_rank_order_and_decode_to_the_module() {
    let close = 0.731_25_f32;
    let next = f32::from_bits(close.to_bits() + 1);
    let mut modules = vec![
        ranked(close, 2, "src"),
        ranked(next, 9, "src"),
        ranked(f32::from_bits(close.to_bits() - 1), 1, "src"),
        ranked(close, 2, "src/a"),
        ranked(close, 2, "src/a/b"),
        ranked(close, 2, "."),
        ranked(close, 1, "z"),
        ranked(close, 256, "src"),
        ranked(close, 255, "src"),
        ranked(close, u64::MAX, "src"),
        ranked(close, 2, "src\u{7f}"),
        ranked(close, 2, "srcé"),
        ranked(close, 2, "src/界"),
        ranked(close, 2, "src/界面"),
        ranked(close, 2, "src-"),
        ranked(0.0, 1, "a"),
        ranked(-0.0, 1, "a"),
        ranked(0.0, 1, "b"),
        ranked(1.5, u64::MAX, "lib"),
        ranked(f32::MIN_POSITIVE, 3, "x"),
        ranked(f32::from_bits(1), 3, "x"),
        ranked(f32::MAX, 3, "x"),
        ranked(f32::INFINITY, 3, "x"),
        ranked(-1.0, 3, "x"),
        ranked(-f32::from_bits(1), 3, "x"),
    ];
    let mut random = Xorshift(0x9e37_79b9_7f4a_7c15);
    let directories = [".", "src", "src/a", "srcé", "src/界", "a/b/c"];
    for _ in 0..5_000 {
        let r = random.next();
        // Scores in a few narrow bands, so that many are equal or adjacent.
        let base = [0.5f32, 0.731_25, 1.0][(r % 3) as usize];
        let score = f32::from_bits(base.to_bits() + (r >> 8) as u32 % 4);
        modules.push(ranked(
            score,
            1 + (r >> 16) % 4,
            directories[((r >> 24) % directories.len() as u64) as usize],
        ));
    }
    for _ in 0..5_000 {
        let r = random.next();
        let score = f32::from_bits((r >> 32) as u32);
        if score.is_nan() {
            continue;
        }
        modules.push(ranked(score, 1 + r % 1_000, "src"));
    }
    for module in &modules {
        let key = s::order::module(module);
        assert_eq!(key[0], s::order::MODULE);
        assert_eq!(&key[5..13], module.key.repository_id.get().to_be_bytes());
        assert_eq!(&key[13..], module.key.directory.as_bytes());
        let parsed = s::order::parse_module(&key).unwrap();
        assert_eq!(parsed.key, module.key);
        assert_eq!(parsed.score.to_bits(), module.score.to_bits());
    }
    let mut by_key = modules.clone();
    by_key.sort_by_key(s::order::module);
    modules.sort_by(d::RankedModule::rank_order);
    let bits = |m: &[d::RankedModule]| {
        m.iter()
            .map(|m| (m.score.to_bits(), m.key.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(bits(&by_key), bits(&modules));
    // Keys of distinct modules differ, and a module's key is its rank order's tie-break.
    let keys: Vec<Vec<u8>> = modules.iter().map(s::order::module).collect();
    for (w, k) in modules.windows(2).zip(keys.windows(2)) {
        let order = w[0].rank_order(&w[1]);
        assert_eq!(k[0].cmp(&k[1]), order, "{w:?}");
    }
    // Other keys do not parse.
    assert!(s::order::parse_module(&[s::order::MODULE; 12]).is_none());
    let mut zero = s::order::module(&ranked(1.0, 1, "src"));
    zero[5..13].copy_from_slice(&0u64.to_be_bytes());
    assert!(s::order::parse_module(&zero).is_none());
    let mut invalid = s::order::module(&ranked(1.0, 1, "."));
    invalid.push(0xff);
    assert!(s::order::parse_module(&invalid).is_none());
    assert!(s::order::parse_module(&corpus::tally_order()).is_none());
    assert_eq!(
        corpus::module_order(),
        [
            &[7, 0x40, 0xbf, 0xff, 0xff][..],
            &[0xff; 8],
            "src/界".as_bytes()
        ]
        .concat()
    );
}

/// A supplied ranking maps to the engine's ranks when present, also empty, and is absent
/// otherwise; more than 100 modules and an invalid repository ID are invalid. The engine checks
/// the ranks, duplicates and repositories.
#[test]
fn a_supplied_module_ranking_maps_its_ranks() {
    let mut request = corpus::cases()
        .into_iter()
        .find_map(|(name, case)| match case {
            corpus::Case::SearchRequest(r) if name == "module-search-ranked" => Some(r),
            _ => None,
        })
        .unwrap();
    let ranked = serving::module_ranking(&request).unwrap().unwrap();
    assert_eq!(
        ranked,
        [
            s::ModuleRank {
                key: d::ModuleKey {
                    repository_id: repo(u64::MAX),
                    directory: "src/界".into(),
                },
                rank: 0,
            },
            s::ModuleRank {
                key: d::ModuleKey {
                    repository_id: repo(u64::MAX),
                    directory: ".".into(),
                },
                rank: 99,
            },
        ]
    );
    let module = |rank: u32| p::ModuleRank {
        repository_id: u64::MAX,
        directory: format!("src/m{rank}"),
        rank,
    };
    let ranking = |modules: Vec<p::ModuleRank>| Some(p::ModuleRanking { modules });
    request.module_ranking = None;
    assert_eq!(serving::module_ranking(&request).unwrap(), None);
    request.module_ranking = ranking(vec![]);
    assert_eq!(serving::module_ranking(&request).unwrap(), Some(vec![]));
    request.module_ranking = ranking((0..MAX_RANKED_MODULES as u32).map(module).collect());
    assert_eq!(
        serving::module_ranking(&request).unwrap().unwrap().len(),
        MAX_RANKED_MODULES
    );
    request.module_ranking = ranking((0..=MAX_RANKED_MODULES as u32).map(module).collect());
    assert!(serving::module_ranking(&request).is_err());
    let mut zero = module(0);
    zero.repository_id = 0;
    request.module_ranking = ranking(vec![zero]);
    assert!(serving::module_ranking(&request).is_err());
}
