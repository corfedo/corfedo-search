use corfedo_model as m;
use corfedo_protocol::{engine as p, mapping::query_to_wire};
use corfedo_query as q;
use corfedo_search as s;
#[allow(dead_code)]
#[path = "support/corpus.rs"]
mod corpus;
fn wire_request() -> p::SearchRequest {
    p::SearchRequest {
        scope: Some(p::ReadScope {
            tenant_id: corpus::uuid(corpus::TENANT),
            repository_ids: vec![u64::MAX],
        }),
        builds: Some(corpus::pins([corpus::pin()])),
        query: Some(query_to_wire(
            &q::PreparedQuery::new(q::SearchAst::Regex {
                pattern: "alpha|β".into(),
                field: None,
                case_mode: corfedo_query::CaseMode::No,
            })
            .unwrap(),
        )),
        options: Some(p::SearchOptions {
            page_size: 20,
            snippet_bytes: 512,
            max_file_bytes: 1024 * 1024,
            result_type: None,
            max_ranges_per_hit: None,
        }),
        budget: Some(m::ExecutionBudget::default().into()),
        ..Default::default()
    }
}
#[test]
fn serving_requests_retain_one_prepared_query_and_reject_invalid_bounds() {
    let mut request = wire_request();
    let domain: s::SearchRequest = (&request).try_into().unwrap();
    match domain.query {
        s::QueryInput::Prepared(q) => assert_eq!(q.patterns().regexes.len(), 1),
        _ => panic!("prepared query required"),
    }
    request.options.as_mut().unwrap().page_size = 0;
    assert!(s::SearchRequest::try_from(&request).is_err());
    request = wire_request();
    request.budget = None;
    assert!(s::SearchRequest::try_from(&request).is_err());
}
#[test]
fn hydrate_target_and_symbol_presence_round_trip() {
    let target = s::HydrateTarget {
        file: (&corpus::position()).try_into().unwrap(),
        range: m::ByteRange::new(0, 3).unwrap(),
        symbol_ordinal: Some(0),
    };
    let wire: p::HydrateTarget = (&target).into();
    assert_eq!(s::HydrateTarget::try_from(&wire).unwrap(), target);
    let kinds = q::SymbolKind::ALL
        .map(s::SymbolRecordKind::Declaration)
        .into_iter()
        .chain([s::SymbolRecordKind::Impl]);
    for kind in kinds {
        let symbol = s::SymbolRecord {
            ordinal: 0,
            name: "Alpha".into(),
            kind,
            range: m::ByteRange::new(0, 5).unwrap(),
            parent_ordinal: None,
            start_line: 1,
            end_line: 2,
        };
        let mut wire: p::SymbolRecord = (&symbol).into();
        assert_eq!(s::SymbolRecord::try_from(&wire).unwrap(), symbol);
        wire.start_line = 0;
        assert!(s::SymbolRecord::try_from(&wire).is_err());
    }
}
#[test]
fn file_reads_take_a_path_and_one_based_line_or_byte_ranges() {
    let read = |path: &str, range| p::ReadFileRequest {
        scope: Some(p::ReadScope {
            tenant_id: corpus::uuid(corpus::TENANT),
            repository_ids: vec![u64::MAX],
        }),
        file: Some(p::FileReference {
            build: Some(corpus::pin()),
            path: path.into(),
        }),
        range,
        max_bytes: 100,
    };
    let lines = |start, end| {
        Some(p::read_file_request::Range::Lines(p::LineRange {
            start,
            end,
        }))
    };
    let domain =
        s::content::ReadFileRequest::try_from(&read("src/a.rs", lines(2, Some(1)))).unwrap();
    assert_eq!(domain.file.path.as_str(), "src/a.rs");
    assert_eq!(
        domain.range,
        Some(s::content::ReadRange::Lines(
            s::content::LineRange::new(2, Some(1)).unwrap()
        ))
    );
    let bytes = Some(p::read_file_request::Range::Bytes(p::ByteRange {
        start: 1,
        end: 3,
    }));
    assert_eq!(
        s::content::ReadFileRequest::try_from(&read("a", bytes))
            .unwrap()
            .range,
        Some(s::content::ReadRange::Bytes(
            m::ByteRange::new(1, 3).unwrap()
        ))
    );
    for path in ["a\\b", "c:a", "snapshots/Error: limit out of range.snap"] {
        assert_eq!(
            s::content::ReadFileRequest::try_from(&read(path, None))
                .unwrap()
                .file
                .path
                .as_str(),
            path
        );
    }
    for invalid in [
        read("src/a.rs", lines(0, None)),
        read("src/a.rs", lines(3, Some(1))),
        read("", None),
        read("src/../a.rs", None),
        read("./a.rs", None),
        read("src/", None),
        read("a\u{0}b", None),
        read("Icon\r", None),
        read(&"p".repeat(4097), None),
    ] {
        assert!(s::content::ReadFileRequest::try_from(&invalid).is_err());
    }
}
#[test]
fn partial_reasons_and_numeric_statistics_are_transport_independent() {
    let summary = m::ExecutionSummary {
        work_units: 7,
        artifacts_examined: 2,
        partial_reasons: vec![
            m::PartialReason::Deadline,
            m::PartialReason::WorkLimit,
            m::PartialReason::Cancelled,
            m::PartialReason::UnavailableArtifact,
            m::PartialReason::FilePolicySkip,
            m::PartialReason::OutputTruncated,
        ],
        retained_results: 21,
    };
    let wire: p::ExecutionSummary = (&summary).into();
    assert_eq!(wire.partial_reasons.len(), 6);
    assert_eq!(wire.retained_results, 21);
}
#[test]
fn a_step_without_progress_is_a_typed_result_with_its_reason_and_execution() {
    let stop = s::NoProgress {
        reason: m::PartialReason::Deadline,
        execution: m::ExecutionSummary {
            work_units: 9,
            artifacts_examined: 1,
            partial_reasons: vec![m::PartialReason::WorkLimit, m::PartialReason::Deadline],
            retained_results: 0,
        },
        shards_pruned: 3,
    };
    let wire: p::SearchResponse = (&stop).into();
    let Some(p::search_response::Result::NoProgress(result)) = wire.result else {
        panic!("no progress result")
    };
    assert_eq!(result.reason, p::PartialReason::Deadline as i32);
    let execution = result.execution.unwrap();
    assert_eq!((execution.work_units, execution.artifacts_examined), (9, 1));
    assert_eq!(
        execution.partial_reasons,
        [
            p::PartialReason::WorkLimit as i32,
            p::PartialReason::Deadline as i32
        ]
    );
}
#[test]
fn a_search_page_carries_rank_keys_of_its_projection_and_its_next() {
    let file = |ordinal: u32| m::FilePosition {
        repository_id: m::RepositoryId::new(u64::MAX).unwrap(),
        partition: 0,
        file_ordinal: ordinal,
    };
    let rank = |relevance: i64, ordinal: u32| {
        s::RankKey::new(
            relevance,
            4,
            s::HitIdentity {
                file: file(ordinal),
            },
        )
    };
    let hit = |relevance: i64, ordinal: u32| s::SearchHit {
        rank: rank(relevance, ordinal),
        file: (&p::FileReference {
            build: Some(corpus::pin()),
            path: format!("src/f{ordinal}.rs"),
        })
            .try_into()
            .unwrap(),
        file_length: 9,
        language: "rust".into(),
        content_match: Some(s::ContentMatch {
            ranges: vec![m::ByteRange::new(1, 4).unwrap()],
            ranges_truncated: false,
            chunks: vec![],
            chunks_truncated: false,
        }),
    };
    let page = s::SearchPage {
        results: vec![
            s::SearchResult::File(hit(9, 3)),
            s::SearchResult::File(hit(2, 1)),
        ],
        execution: m::ExecutionSummary {
            partial_reasons: vec![m::PartialReason::WorkLimit],
            ..Default::default()
        },
        // A rejection committed after the last hit.
        next: Some(s::SearchPosition::FileMatch(rank(1, 7))),
        shards_pruned: 2,
        unsearched_texts: vec!["fn".into(), "is it".into()],
    };
    for (result_type, wire_type, projection) in [
        (
            s::ResultType::FileMatch,
            p::SearchResultType::FileMatch,
            s::order::FILE_MATCH,
        ),
        (
            s::ResultType::FileName,
            p::SearchResultType::FileName,
            s::order::FILE_NAME,
        ),
    ] {
        let mut page = page.clone();
        if result_type == s::ResultType::FileName {
            page.next = Some(s::SearchPosition::FileName(rank(1, 7)));
        }
        let Some(p::search_response::Result::Page(wire)) =
            corfedo_protocol::serving::search_response(
                &page,
                result_type,
                p::ModuleRankingSource::Node,
            )
            .result
        else {
            panic!("page result")
        };
        assert_eq!(wire.result_type, wire_type as i32);
        assert_eq!(wire.module_ranking, p::ModuleRankingSource::Node as i32);
        assert_eq!(wire.next, s::order::ranked(projection, &rank(1, 7)));
        assert_eq!(wire.unsearched_texts, ["fn", "is it"]);
        let files: Vec<_> = wire
            .results
            .iter()
            .map(|r| match &r.result {
                Some(p::search_result::Result::File(f)) => f.as_ref().clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            files.iter().map(|f| f.order.clone()).collect::<Vec<_>>(),
            [
                s::order::ranked(projection, &rank(9, 3)),
                s::order::ranked(projection, &rank(2, 1))
            ]
        );
        assert_eq!(files[0].position, Some((&file(3)).into()));
        assert_eq!(files[0].file.as_ref().unwrap().path, "src/f3.rs");
        assert_eq!(
            files[0].content_match.as_ref().unwrap().ranges,
            [p::ByteRange { start: 1, end: 4 }]
        );
        // Keys parse back as positions of the same projection only.
        let mut request = wire_request();
        request.options.as_mut().unwrap().result_type = Some(wire_type as i32);
        request.after = wire.next.clone();
        let after = s::SearchRequest::try_from(&request).unwrap().after;
        assert_eq!(after, page.next);
    }
    let repositories = s::SearchPage {
        results: vec![s::SearchResult::Repository(s::RepositoryRank {
            relevance: 0,
            identity: m::RepositoryId::new(5).unwrap(),
        })],
        execution: Default::default(),
        next: None,
        shards_pruned: 0,
        unsearched_texts: vec![],
    };
    let wire = corfedo_protocol::serving::search_page(
        &repositories,
        s::ResultType::Repository,
        p::ModuleRankingSource::Supplied,
    );
    assert_eq!(wire.result_type, p::SearchResultType::Repository as i32);
    assert_eq!(wire.module_ranking, p::ModuleRankingSource::Supplied as i32);
    assert!(wire.next.is_empty());
    assert_eq!(
        wire.results[0].result,
        Some(p::search_result::Result::Repository(p::RepositoryResult {
            repository_id: 5,
            order: s::order::repository(&s::RepositoryRank {
                relevance: 0,
                identity: m::RepositoryId::new(5).unwrap(),
            }),
        }))
    );
}
#[test]
fn a_search_request_takes_a_text_node_and_a_tally_maps_one() {
    let text = p::SearchAst {
        node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
            children: vec![
                p::SearchAst {
                    node: Some(p::search_ast::Node::Text(p::TextNode {
                        text: "retry budget".into(),
                    })),
                },
                corpus::literal(None),
            ],
        })),
    };
    let mut request = wire_request();
    request.query = Some(text.clone());
    let domain = s::SearchRequest::try_from(&request).unwrap();
    let s::QueryInput::Prepared(query) = &domain.query else {
        panic!("prepared query required")
    };
    let terms: Vec<_> = query
        .ranking_terms()
        .iter()
        .map(|t| t.text.as_str())
        .collect();
    assert!(
        terms.contains(&"retry") && terms.contains(&"budget"),
        "{terms:?}"
    );
    assert!(!query.module_text().is_empty());
    let tally = p::TallyRequest {
        query: Some(text),
        ..tally_request()
    };
    assert!(matches!(
        s::TallyRequest::try_from(&tally).unwrap().query,
        s::QueryInput::Prepared(_)
    ));
}
#[test]
fn maximum_fields_fit_model_output_accounting() {
    use prost::Message;
    let file = p::FilePosition {
        repository_id: u64::MAX,
        partition: u32::MAX,
        file_ordinal: u32::MAX,
    };
    let path = "p".repeat(4096);
    let snippet = "s".repeat(s::MAX_SNIPPET_BYTES);
    let language = "objective-cpp".to_owned();
    let hit = p::FileSearchResult {
        order: s::order::ranked(
            s::order::FILE_MATCH,
            &s::RankKey::new(
                0,
                u32::MAX,
                s::HitIdentity {
                    file: (&file).try_into().unwrap(),
                },
            ),
        ),
        position: Some(file),
        file: Some(p::FileReference {
            build: Some(corpus::pin()),
            path: path.clone(),
        }),
        file_length: u64::MAX,
        language: language.clone(),
        content_match: Some(p::SearchContentMatch {
            ranges: vec![p::ByteRange {
                start: u64::MAX - 1,
                end: u64::MAX,
            }],
            ranges_truncated: true,
            chunks: vec![p::SourceChunk {
                range: Some(p::ByteRange {
                    start: 0,
                    end: snippet.len() as u64,
                }),
                content: snippet.clone(),
                highlights: vec![p::ByteRange { start: 0, end: 1 }],
                start_line: u32::MAX,
                end_line: u32::MAX,
                cut_before: false,
                cut_after: false,
            }],
            chunks_truncated: true,
        }),
    };
    assert!(
        hit.encoded_len() + 6
            <= path.len()
                + language.len()
                + snippet.len()
                + s::HIT_OVERHEAD_BYTES
                + 24
                + 32
                + 24
                + 64
    );
    let mut hydrated = p::HydratedMatch {
        status: p::ReadStatus::InvalidReference as i32,
        target: Some(p::HydrateTarget {
            file: Some(file),
            range: Some(p::ByteRange {
                start: u64::MAX,
                end: u64::MAX,
            }),
            symbol_ordinal: Some(u32::MAX),
        }),
        path,
        snippet,
        symbol: None,
        language: "objective-cpp".into(),
    };
    assert!(
        hydrated.encoded_len() + 6
            <= hydrated.path.len()
                + hydrated.language.len()
                + hydrated.snippet.len()
                + s::HIT_OVERHEAD_BYTES
    );
    hydrated.symbol = Some(p::SymbolRecord {
        ordinal: u32::MAX,
        name: "n".repeat(1024 * 1024),
        kind: p::SymbolKind::Resource as i32,
        range: Some(p::ByteRange {
            start: u64::MAX,
            end: u64::MAX,
        }),
        parent_ordinal: Some(u32::MAX),
        start_line: u32::MAX,
        end_line: u32::MAX,
    });
    assert!(
        hydrated.encoded_len() + 6
            <= hydrated.path.len()
                + hydrated.language.len()
                + hydrated.snippet.len()
                + s::HIT_OVERHEAD_BYTES
                + hydrated.symbol.as_ref().unwrap().name.len()
                + s::SYMBOL_OVERHEAD_BYTES
    );
}

#[test]
fn build_pins_with_lists_of_unequal_length_are_rejected() {
    let valid = wire_request();
    assert_eq!(s::SearchRequest::try_from(&valid).unwrap().builds.len(), 1);
    let broken: [fn(&mut p::BuildPins); 4] = [
        |v| v.repository_ids.push(7),
        |v| v.attempts.push(2),
        |v| v.build_ids = v.build_ids.slice(..15),
        |v| v.build_ids = [v.build_ids.as_ref(), &[1; 16]].concat().into(),
    ];
    for change in broken {
        let mut search = valid.clone();
        change(search.builds.as_mut().unwrap());
        assert!(s::SearchRequest::try_from(&search).is_err());
    }
}

#[test]
fn ten_thousand_build_requests_fit_the_message_limit() {
    use prost::Message;
    let builds = corpus::pins((1..=10_000).map(|repository_id| p::BuildPin {
        repository_id,
        ..corpus::pin()
    }));
    let scope = p::ReadScope {
        tenant_id: corpus::uuid(corpus::TENANT),
        repository_ids: (1..=10_000).collect(),
    };
    let mut search = wire_request();
    search.scope = Some(scope);
    search.builds = Some(builds);
    assert!(search.encoded_len() < 4 * 1024 * 1024);
    assert_eq!(
        s::SearchRequest::try_from(&search).unwrap().builds.len(),
        10_000
    );
}

#[test]
fn projection_options_and_positions_reject_undefined_or_mismatched_forms() {
    for kind in [0, -1, 999] {
        let mut request = wire_request();
        request.options.as_mut().unwrap().result_type = Some(kind);
        assert!(s::SearchRequest::try_from(&request).is_err());
    }
    for cap in [0, 257] {
        let mut request = wire_request();
        request.options.as_mut().unwrap().max_ranges_per_hit = Some(cap);
        assert!(s::SearchRequest::try_from(&request).is_err());
    }
    for kind in [
        p::SearchResultType::FileMatch,
        p::SearchResultType::FileName,
        p::SearchResultType::Repository,
    ] {
        let mut request = wire_request();
        request.options.as_mut().unwrap().result_type = Some(kind as i32);
        let domain = s::SearchRequest::try_from(&request).unwrap();
        assert_eq!(domain.options.max_ranges_per_hit, 32);
    }
    // `after` is checked by shape: projection byte, layout and length. File-match and file-name
    // keys are rank keys under their projection byte; repository keys hold the repository.
    let file_match = corpus::search_order(s::order::FILE_MATCH, 1, 0);
    let file_name = corpus::search_order(s::order::FILE_NAME, 1, 0);
    let repository = s::order::repository(&s::RepositoryRank {
        relevance: 0,
        identity: m::RepositoryId::new(7).unwrap(),
    });
    let after = |kind: p::SearchResultType, key: &[u8]| {
        let mut request = wire_request();
        request.options.as_mut().unwrap().result_type = Some(kind as i32);
        request.after = key.to_vec();
        s::SearchRequest::try_from(&request).map(|r| r.after)
    };
    let rank = s::order::parse_ranked(s::order::FILE_MATCH, &file_match).unwrap();
    assert_eq!(
        after(p::SearchResultType::FileMatch, &file_match).unwrap(),
        Some(s::SearchPosition::FileMatch(rank.clone()))
    );
    assert_eq!(
        after(p::SearchResultType::FileName, &file_name).unwrap(),
        Some(s::SearchPosition::FileName(rank))
    );
    assert!(matches!(
        after(p::SearchResultType::Repository, &repository).unwrap(),
        Some(s::SearchPosition::Repository(r)) if r.identity.get() == 7
    ));
    assert_eq!(after(p::SearchResultType::FileMatch, &[]).unwrap(), None);
    let malformed = after(p::SearchResultType::FileMatch, &file_match[1..])
        .unwrap_err()
        .to_string();
    for (kind, key) in [
        (
            p::SearchResultType::FileMatch,
            &file_match[..file_match.len() - 1],
        ),
        (
            p::SearchResultType::FileMatch,
            &[file_match.as_slice(), &[0]].concat()[..],
        ),
        (p::SearchResultType::FileMatch, &file_name[..]),
        (p::SearchResultType::FileMatch, &repository[..]),
        (p::SearchResultType::FileName, &file_match[..]),
        (p::SearchResultType::Repository, &file_match[..]),
        // A module rank above 100, which no search writes.
        (
            p::SearchResultType::FileMatch,
            &corpus::search_order(s::order::FILE_MATCH, 1, 101)[..],
        ),
        (
            p::SearchResultType::FileName,
            &corpus::search_order(s::order::FILE_NAME, 1, u32::MAX)[..],
        ),
        // Repository ID 0.
        (
            p::SearchResultType::Repository,
            &[s::order::REPOSITORY, 0, 0, 0, 0, 0, 0, 0, 0][..],
        ),
    ] {
        assert_eq!(
            after(kind, key).unwrap_err().to_string(),
            malformed,
            "{kind:?} {key:02x?}"
        );
    }
}

#[test]
fn order_keys_compare_as_their_ranks_and_parse_back() {
    let position = |repository: u64, partition: u32, file: u32| corfedo_model::FilePosition {
        repository_id: corfedo_model::RepositoryId::new(repository).unwrap(),
        partition,
        file_ordinal: file,
    };
    let mut ranks = vec![];
    for relevance in [0, 1, 999, 1_000, i64::MAX] {
        for module_rank in [0, 1, 7, 99, 100] {
            for (r, p, f) in [
                (1, 0, 0),
                (1, 0, 1),
                (1, 1, 0),
                (2, 0, 0),
                (u64::MAX, u32::MAX, u32::MAX),
            ] {
                ranks.push(s::RankKey::new(
                    relevance,
                    module_rank,
                    s::HitIdentity {
                        file: position(r, p, f),
                    },
                ));
            }
        }
    }
    for a in &ranks {
        for projection in [s::order::FILE_MATCH, s::order::FILE_NAME] {
            let key = s::order::ranked(projection, a);
            assert_eq!(s::order::parse_ranked(projection, &key).as_ref(), Some(a));
            for b in &ranks {
                assert_eq!(key.cmp(&s::order::ranked(projection, b)), a.cmp(b));
            }
        }
        let key = s::order::ranked(s::order::FILE_MATCH, a);
        assert_eq!(s::order::parse_ranked(s::order::FILE_NAME, &key), None);
    }
    // A search writes module ranks 0 to 99, or 100 for a file without a ranked module.
    for module_rank in [101, u32::MAX] {
        let rank = s::RankKey::new(
            1,
            module_rank,
            s::HitIdentity {
                file: position(1, 0, 0),
            },
        );
        for projection in [s::order::FILE_MATCH, s::order::FILE_NAME] {
            assert_eq!(
                s::order::parse_ranked(projection, &s::order::ranked(projection, &rank)),
                None
            );
        }
    }
    let usage = s::order::usage(&position(3, 1, 2));
    assert_eq!(s::order::parse_usage(&usage), Some(position(3, 1, 2)));
    assert!(s::order::usage(&position(3, 1, 2)) < s::order::usage(&position(3, 2, 0)));
}

#[test]
fn the_csharp_wire_cases_carry_the_engine_order_keys() {
    // `tests/dotnet/Corfedo.Engine.Protocol.Tests/WireCases.cs` builds its keys with these bytes.
    let hex = |key: Vec<u8>| key.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert_eq!(
        hex(corpus::search_order(s::order::FILE_MATCH, 5, 100)),
        "017ffffffffffffffa00000064ffffffffffffffff0000000000000000"
    );
    assert_eq!(
        hex(corpus::tally_order()),
        "06ffffffffffffffff0000000000000000"
    );
    assert_eq!(
        hex(corpus::symbol_order()),
        "057ffffffffffffffaffffffffffffffff000000000000000000000003"
    );
}

fn tally_request() -> p::TallyRequest {
    let search = wire_request();
    p::TallyRequest {
        scope: search.scope,
        query: search.query,
        max_file_bytes: 1024 * 1024,
        budget: search.budget,
        builds: search.builds,
        after: vec![],
    }
}

#[test]
fn tally_requests_map_like_search_requests_and_take_only_tally_keys() {
    let request = tally_request();
    let domain = s::TallyRequest::try_from(&request).unwrap();
    match &domain.query {
        s::QueryInput::Prepared(q) => assert_eq!(q.patterns().regexes.len(), 1),
        _ => panic!("prepared query required"),
    }
    assert_eq!(domain.max_file_bytes, 1024 * 1024);
    assert_eq!(domain.after, None);
    assert_eq!(domain.builds.len(), 1);
    // The fields a search requires.
    for invalid in [
        p::TallyRequest {
            scope: None,
            ..tally_request()
        },
        p::TallyRequest {
            query: None,
            ..tally_request()
        },
        p::TallyRequest {
            budget: None,
            ..tally_request()
        },
    ] {
        assert!(s::TallyRequest::try_from(&invalid).is_err(), "{invalid:?}");
    }
    let position = corfedo_model::FilePosition {
        repository_id: corfedo_model::RepositoryId::new(7).unwrap(),
        partition: 2,
        file_ordinal: u32::MAX,
    };
    let mut request = tally_request();
    request.after = s::order::tally(&position);
    assert_eq!(
        s::TallyRequest::try_from(&request).unwrap().after,
        Some(position)
    );
    // No key of another layout is a tally key: every search key, and tally keys of the wrong
    // length or with no repository.
    let rank = s::RankKey::new(1, 0, s::HitIdentity { file: position });
    let tally = s::order::tally(&position);
    let mut trailing = tally.clone();
    trailing.push(0);
    let mut no_repository = tally.clone();
    no_repository[1..9].fill(0);
    for (name, key) in [
        ("file match", s::order::ranked(s::order::FILE_MATCH, &rank)),
        ("file name", s::order::ranked(s::order::FILE_NAME, &rank)),
        (
            "repository",
            s::order::repository(&s::RepositoryRank {
                relevance: 0,
                identity: position.repository_id,
            }),
        ),
        ("usage", s::order::usage(&position)),
        (
            "symbol",
            s::order::symbol(&s::SymbolRank {
                relevance: 0,
                identity: s::SymbolIdentity {
                    file: position,
                    ordinal: 1,
                },
            }),
        ),
        ("trailing byte", trailing),
        ("truncated", tally[..tally.len() - 1].to_vec()),
        ("repository 0", no_repository),
    ] {
        request.after = key;
        assert!(s::TallyRequest::try_from(&request).is_err(), "{name}");
    }
    // No request that takes a key takes a tally key.
    for kind in [
        p::SearchResultType::FileMatch,
        p::SearchResultType::FileName,
        p::SearchResultType::Repository,
    ] {
        let mut search = wire_request();
        search.options.as_mut().unwrap().result_type = Some(kind as i32);
        search.after = tally.clone();
        assert!(s::SearchRequest::try_from(&search).is_err(), "{kind:?}");
    }
    let usages = p::FindUsagesRequest {
        scope: wire_request().scope,
        builds: wire_request().builds,
        name: "alpha".into(),
        page_size: 20,
        max_file_bytes: 1024 * 1024,
        budget: Some(m::ExecutionBudget::default().into()),
        after: tally.clone(),
        ..Default::default()
    };
    assert!(s::UsageRequest::try_from(&usages).is_err());
    // The same requests take their own keys.
    let mut search = wire_request();
    search.after = s::order::ranked(s::order::FILE_MATCH, &rank);
    assert!(s::SearchRequest::try_from(&search).is_ok());
    let usages = p::FindUsagesRequest {
        after: s::order::usage(&position),
        ..usages
    };
    assert!(s::UsageRequest::try_from(&usages).is_ok());
}

#[test]
fn tally_steps_and_stops_map_to_their_results() {
    let repository = |id| corfedo_model::RepositoryId::new(id).unwrap();
    let next = corfedo_model::FilePosition {
        repository_id: repository(9),
        partition: 1,
        file_ordinal: 4,
    };
    let step = s::TallyStep {
        files: 7,
        repositories: [(repository(2), 3), (repository(9), 4)].into(),
        languages: [("go".to_owned(), 2), ("rust".to_owned(), 5)].into(),
        next: Some(next),
        execution: m::ExecutionSummary {
            work_units: 11,
            artifacts_examined: 2,
            partial_reasons: vec![m::PartialReason::WorkLimit],
            retained_results: 0,
        },
        shards_pruned: 1,
        unsearched_texts: vec!["fn".into()],
    };
    let wire: p::TallyResponse = (&step).into();
    let Some(p::tally_response::Result::Step(result)) = wire.result else {
        panic!("tally step")
    };
    assert_eq!(result.files, 7);
    assert_eq!(
        result
            .repositories
            .iter()
            .map(|r| (r.repository_id, r.files))
            .collect::<Vec<_>>(),
        [(2, 3), (9, 4)]
    );
    assert_eq!(
        result
            .languages
            .iter()
            .map(|l| (l.language.as_str(), l.files))
            .collect::<Vec<_>>(),
        [("go", 2), ("rust", 5)]
    );
    assert_eq!(s::order::parse_tally(&result.next), Some(next));
    assert_eq!(result.next_repository_id, 9);
    assert_eq!(result.unsearched_texts, ["fn"]);
    let execution = result.execution.unwrap();
    assert_eq!(execution.work_units, 11);
    assert_eq!(
        execution.partial_reasons,
        [p::PartialReason::WorkLimit as i32]
    );
    let complete = s::TallyStep { next: None, ..step };
    let Some(p::tally_response::Result::Step(result)) = p::TallyResponse::from(&complete).result
    else {
        panic!("tally step")
    };
    assert!(result.next.is_empty());
    assert_eq!(result.next_repository_id, 0);
    let stop = s::NoProgress {
        reason: m::PartialReason::Cancelled,
        execution: m::ExecutionSummary {
            work_units: 13,
            artifacts_examined: 1,
            partial_reasons: vec![m::PartialReason::Cancelled, m::PartialReason::WorkLimit],
            retained_results: 0,
        },
        shards_pruned: 3,
    };
    let Some(p::tally_response::Result::NoProgress(result)) = p::TallyResponse::from(&stop).result
    else {
        panic!("no progress result")
    };
    assert_eq!(result.reason, p::PartialReason::Cancelled as i32);
    assert_eq!(
        result.execution,
        Some(p::ExecutionSummary {
            work_units: 13,
            artifacts_examined: 1,
            partial_reasons: vec![
                p::PartialReason::Cancelled as i32,
                p::PartialReason::WorkLimit as i32
            ],
            ..Default::default()
        })
    );
}
#[test]
fn every_query_validation_error_maps_to_its_query_error() {
    use q::ValidateError as E;
    let cases = [
        (E::TooDeep, p::QueryError::TooDeep),
        (E::TooManyNodes, p::QueryError::TooManyNodes),
        (E::TooManyPatterns, p::QueryError::TooManyPatterns),
        (E::TooMuchText, p::QueryError::TooMuchText),
        (E::EmptyGroup, p::QueryError::EmptyGroup),
        (E::UnanchoredNot, p::QueryError::UnanchoredNot),
        (E::EmptyLeaf, p::QueryError::EmptyLeaf),
        (E::TooLong, p::QueryError::TooLong),
        (E::InvalidRegex, p::QueryError::InvalidRegex),
        (E::InvalidGlob, p::QueryError::InvalidGlob),
        (E::UnsupportedField, p::QueryError::UnsupportedField),
        (E::TooManyWords, p::QueryError::NameWordCount),
        (E::NoTerms, p::QueryError::NoTerms),
        (E::TooManyTerms, p::QueryError::TooManyTerms),
    ];
    for (error, reason) in &cases {
        assert_eq!(p::QueryError::from(error), *reason, "{error:?}");
    }
    // Each error has its own value, and every value but the unspecified one names an error.
    let mut reasons: Vec<i32> = cases.iter().map(|(_, reason)| *reason as i32).collect();
    reasons.sort_unstable();
    reasons.dedup();
    let defined: Vec<i32> = (1..)
        .take_while(|v| p::QueryError::try_from(*v).is_ok())
        .collect();
    assert_eq!(reasons, defined);
}
#[test]
fn a_lookup_name_matcher_or_path_regex_that_does_not_run_is_a_query_error() {
    let lookup =
        |name: p::symbol_name_matcher::Matcher, path_regex: Option<&str>| p::SymbolLookupRequest {
            scope: wire_request().scope,
            builds: wire_request().builds,
            name: Some(p::SymbolNameMatcher {
                matcher: Some(name),
            }),
            path_regex: path_regex.map(Into::into),
            page_size: 10,
            max_file_bytes: 1024,
            budget: Some(m::ExecutionBudget::default().into()),
            ..Default::default()
        };
    let regex = |pattern: &str| {
        p::symbol_name_matcher::Matcher::Regex(p::TextMatcher {
            text: pattern.into(),
            case_mode: p::CaseMode::Auto as i32,
        })
    };
    let contains = |text: String| {
        p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
            text,
            case_mode: p::CaseMode::No as i32,
        })
    };
    let query_error =
        |request: &p::SymbolLookupRequest| match s::SymbolLookupRequest::try_from(request) {
            Err(corfedo_protocol::mapping::MappingError::Query(error)) => Some(error),
            _ => None,
        };
    use q::ValidateError as E;
    for (request, error) in [
        (lookup(regex("Alpha("), None), E::InvalidRegex),
        (lookup(regex("alpha"), Some("src/(")), E::InvalidRegex),
        (lookup(regex("alpha"), Some("")), E::EmptyLeaf),
        (lookup(regex("alpha"), Some(&"a".repeat(257))), E::TooLong),
        (lookup(contains(String::new()), None), E::EmptyLeaf),
        (lookup(contains("a".repeat(1025)), None), E::TooLong),
        (
            lookup(
                p::symbol_name_matcher::Matcher::Words(p::NameWords {
                    words: vec!["a".into(); 17],
                    phrase: false,
                }),
                None,
            ),
            E::TooManyWords,
        ),
    ] {
        assert_eq!(query_error(&request), Some(error));
    }
    assert!(s::SymbolLookupRequest::try_from(&lookup(regex("^alpha"), Some("^src/"))).is_ok());
    // A request without a matcher is malformed, not a query error.
    let empty = p::SymbolLookupRequest {
        name: Some(p::SymbolNameMatcher { matcher: None }),
        ..lookup(regex("alpha"), None)
    };
    assert!(matches!(
        s::SymbolLookupRequest::try_from(&empty),
        Err(corfedo_protocol::mapping::MappingError::Invalid(_))
    ));
}

fn lookup_request() -> p::SymbolLookupRequest {
    p::SymbolLookupRequest {
        scope: wire_request().scope,
        builds: wire_request().builds,
        name: Some(p::SymbolNameMatcher {
            matcher: Some(p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
                text: "alpha".into(),
                case_mode: p::CaseMode::No as i32,
            })),
        }),
        page_size: 10,
        max_file_bytes: 1024,
        budget: Some(m::ExecutionBudget::default().into()),
        ..Default::default()
    }
}

#[test]
fn a_lookup_takes_a_declaration_order_key_as_after_and_rejects_other_keys() {
    let position = corfedo_model::FilePosition {
        repository_id: corfedo_model::RepositoryId::new(7).unwrap(),
        partition: 2,
        file_ordinal: u32::MAX,
    };
    let rank = s::SymbolRank {
        relevance: 42,
        identity: s::SymbolIdentity {
            file: position,
            ordinal: 5,
        },
    };
    let mut request = lookup_request();
    assert_eq!(
        s::SymbolLookupRequest::try_from(&request).unwrap().after,
        None
    );
    request.after = s::order::symbol(&rank);
    assert_eq!(
        s::SymbolLookupRequest::try_from(&request).unwrap().after,
        Some(rank.clone())
    );
    let key = s::order::symbol(&rank);
    let mut trailing = key.clone();
    trailing.push(0);
    let mut other_projection = key.clone();
    other_projection[0] = s::order::FILE_MATCH;
    for (name, key) in [
        (
            "file match",
            s::order::ranked(
                s::order::FILE_MATCH,
                &s::RankKey::new(42, 0, s::HitIdentity { file: position }),
            ),
        ),
        ("usage", s::order::usage(&position)),
        ("tally", s::order::tally(&position)),
        ("other projection", other_projection),
        ("trailing byte", trailing),
        ("truncated", key[..key.len() - 1].to_vec()),
    ] {
        request.after = key;
        // A malformed request, not a query error.
        assert!(
            matches!(
                s::SymbolLookupRequest::try_from(&request),
                Err(corfedo_protocol::mapping::MappingError::Invalid(_))
            ),
            "{name}"
        );
    }
}

#[test]
fn a_lookup_page_carries_its_hits_order_keys_totals_and_has_more() {
    let repository = |id| corfedo_model::RepositoryId::new(id).unwrap();
    let file = corfedo_model::FilePosition {
        repository_id: repository(9),
        partition: 1,
        file_ordinal: 4,
    };
    let rank = s::SymbolRank {
        relevance: 3,
        identity: s::SymbolIdentity { file, ordinal: 2 },
    };
    let page = s::SymbolLookupPage {
        hits: vec![s::SymbolLookupHit {
            rank: rank.clone(),
            target: s::HydrateTarget {
                file,
                range: m::ByteRange::new(4, 9).unwrap(),
                symbol_ordinal: Some(2),
            },
        }],
        totals: s::DeclarationTotals {
            declarations: 7,
            repositories: [(repository(2), 3), (repository(9), 4)].into(),
            languages: [("go".to_owned(), 2), ("rust".to_owned(), 5)].into(),
        },
        execution: m::ExecutionSummary::default(),
        has_more: true,
    };
    let Some(p::symbol_lookup_response::Result::Page(wire)) =
        p::SymbolLookupResponse::from(&page).result
    else {
        panic!("lookup page")
    };
    assert_eq!(wire.hits.len(), 1);
    assert_eq!(s::order::parse_symbol(&wire.hits[0].order), Some(rank));
    assert_eq!(
        wire.hits[0].target.as_ref().unwrap().symbol_ordinal,
        Some(2)
    );
    let totals = wire.totals.unwrap();
    assert_eq!(totals.declarations, 7);
    assert_eq!(
        totals
            .repositories
            .iter()
            .map(|r| (r.repository_id, r.declarations))
            .collect::<Vec<_>>(),
        [(2, 3), (9, 4)]
    );
    assert_eq!(
        totals
            .languages
            .iter()
            .map(|l| (l.language.as_str(), l.declarations))
            .collect::<Vec<_>>(),
        [("go", 2), ("rust", 5)]
    );
    assert!(wire.has_more);
    assert!(wire.execution.is_some());
}

#[test]
fn unsearched_texts_fit_their_response_accounting() {
    use prost::Message;
    let text = "a".repeat(q::MAX_TEXT_NODE_BYTES);
    let page = p::SearchPage {
        unsearched_texts: vec![text.clone()],
        ..Default::default()
    };
    assert!(page.encoded_len() <= text.len() + s::UNSEARCHED_TEXT_OVERHEAD_BYTES);
    let step = p::TallyStep {
        unsearched_texts: vec![text.clone()],
        ..Default::default()
    };
    assert!(step.encoded_len() <= text.len() + s::UNSEARCHED_TEXT_OVERHEAD_BYTES);
}

#[test]
fn declaration_hits_and_totals_entries_fit_their_response_accounting() {
    use prost::Message;
    let file = p::FilePosition {
        repository_id: u64::MAX,
        partition: u32::MAX,
        file_ordinal: u32::MAX,
    };
    let hit = p::SymbolLookupHit {
        target: Some(p::HydrateTarget {
            file: Some(file),
            range: Some(p::ByteRange {
                start: u64::MAX,
                end: u64::MAX,
            }),
            symbol_ordinal: Some(u32::MAX),
        }),
        order: s::order::symbol(&s::SymbolRank {
            relevance: 0,
            identity: s::SymbolIdentity {
                file: (&file).try_into().unwrap(),
                ordinal: u32::MAX,
            },
        }),
    };
    // Each repeated entry adds its tag and a length of at most three bytes.
    assert!(hit.encoded_len() + 4 <= s::HIT_OVERHEAD_BYTES);
    let repository = p::RepositoryDeclarations {
        repository_id: u64::MAX,
        declarations: u64::MAX,
    };
    assert!(repository.encoded_len() + 4 <= s::TALLY_ENTRY_BYTES);
    let language = p::LanguageDeclarations {
        language: "l".repeat(128),
        declarations: u64::MAX,
    };
    assert!(language.encoded_len() + 4 <= s::TALLY_ENTRY_BYTES + language.language.len());
}
