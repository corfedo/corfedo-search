use corfedo_model as m;
use corfedo_protocol::{engine as p, mapping::*};
use corfedo_query as q;
use prost::Message;
mod support {
    pub mod corpus;
}
use support::corpus;
/// An encoded query of at most 128 KiB, decoded within protobuf's recursion limit and then
/// prepared, which checks domain depth and breadth before recursive conversion or pattern
/// compilation.
fn decode_query(bytes: &[u8]) -> Option<q::PreparedQuery> {
    if bytes.len() > 128 * 1024 {
        return None;
    }
    query_from_wire(&p::SearchAst::decode(bytes).ok()?).ok()
}
#[test]
fn identity_and_artifact_mapping_roundtrip() {
    let c: m::ContentIdentity = (&corpus::content()).try_into().unwrap();
    assert_eq!(p::ContentIdentity::from(&c), corpus::content());
    let wire = corpus::artifact(p::ArtifactKind::Shard);
    let a: m::ArtifactReference = (&wire).try_into().unwrap();
    assert_eq!(p::ArtifactReference::from(&a), wire);
    let n: m::NodeIdentity = (&corpus::node()).try_into().unwrap();
    assert_eq!(p::NodeIdentity::from(&n), corpus::node());
}
#[test]
fn invalid_ids_attempts_hashes_enums_paths_are_rejected() {
    let mut c = corpus::content();
    c.repository_id = 0;
    assert!(m::ContentIdentity::try_from(&c).is_err());
    c = corpus::content();
    c.build.as_mut().unwrap().attempt = 0;
    assert!(m::ContentIdentity::try_from(&c).is_err());
    c = corpus::content();
    c.build = None;
    assert!(m::ContentIdentity::try_from(&c).is_err());
    for kind in [0, p::SymbolKind::Impl as i32, 999] {
        let mut a = corpus::artifact(p::ArtifactKind::Shard);
        a.kind = kind;
        assert!(m::ArtifactReference::try_from(&a).is_err());
    }
    let mut a = corpus::artifact(p::ArtifactKind::Shard);
    a.sha256.pop();
    assert!(m::ArtifactReference::try_from(&a).is_err());
    a = corpus::artifact(p::ArtifactKind::Shard);
    a.location.as_mut().unwrap().key = "../escape".into();
    assert!(m::ArtifactReference::try_from(&a).is_err());
    a = corpus::artifact(p::ArtifactKind::Shard);
    a.partition = None;
    assert!(m::ArtifactReference::try_from(&a).is_err());
}
#[test]
fn malformed_query_fields_and_oneofs_rejected() {
    assert!(query_from_wire(&p::SearchAst::default()).is_err());
    for v in [0, 7, 999] {
        assert!(query_from_wire(&corpus::literal(Some(v))).is_err());
    }
    assert!(
        query_from_wire(&p::SearchAst {
            node: Some(p::search_ast::Node::NotNode(Box::new(p::NotNode {
                inner: None
            })))
        })
        .is_err()
    );
    for mode in [-1, 999] {
        assert!(
            query_from_wire(&p::SearchAst {
                node: Some(p::search_ast::Node::Literal(p::LiteralNode {
                    text: "x".into(),
                    field: None,
                    case_mode: mode
                }))
            })
            .is_err()
        );
    }
    for kind in [0, p::SymbolKind::Impl as i32, 999] {
        assert!(
            query_from_wire(&p::SearchAst {
                node: Some(p::search_ast::Node::Filter(p::FilterNode {
                    kind: Some(p::filter_node::Kind::SymbolKind(kind))
                }))
            })
            .is_err()
        );
    }
}
#[test]
fn wire_depth_and_breadth_checked_before_conversion() {
    let mut ast = corpus::literal(None);
    for _ in 0..q::MAX_AST_DEPTH {
        ast = p::SearchAst {
            node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
                children: vec![ast],
            })),
        };
    }
    assert!(matches!(
        query_from_wire(&ast),
        Err(MappingError::Query(q::ValidateError::TooDeep))
    ));
    let broad = p::SearchAst {
        node: Some(p::search_ast::Node::OrNode(p::BooleanNode {
            children: vec![corpus::literal(None); q::MAX_AST_NODES],
        })),
    };
    assert!(matches!(
        query_from_wire(&broad),
        Err(MappingError::Query(q::ValidateError::TooManyNodes))
    ));
}
#[test]
fn decoder_size_recursion_and_malformed_input_are_bounded() {
    assert!(decode_query(&vec![0; 128 * 1024 + 1]).is_none());
    assert!(decode_query(&[0xff]).is_none());
    let mut ast = corpus::literal(None);
    for _ in 0..120 {
        ast = p::SearchAst {
            node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
                children: vec![ast],
            })),
        };
    }
    assert!(decode_query(&ast.encode_to_vec()).is_none());
}
#[test]
fn query_corpus_roundtrips_valid_intent() {
    for (name, case) in corpus::cases() {
        if let corpus::Case::Query(wire) = case {
            if name.ends_with("zero") || name.ends_with("unknown") {
                continue;
            }
            let query = query_from_wire(&wire).unwrap();
            let back = query_from_wire(&query_to_wire(&query)).unwrap();
            assert_eq!(query, back, "{name}");
        }
    }
}
#[test]
fn a_text_node_maps_in_both_directions_with_its_text_as_sent() {
    let query = q::PreparedQuery::new(q::SearchAst::And(vec![
        q::SearchAst::Text {
            text: "retry Budget".into(),
        },
        q::SearchAst::Not(Box::new(q::SearchAst::Text {
            text: "tests".into(),
        })),
    ]))
    .unwrap();
    let wire = query_to_wire(&query);
    let Some(p::search_ast::Node::AndNode(and)) = &wire.node else {
        panic!("{wire:?}")
    };
    assert!(and.children.contains(&p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode {
            text: "retry Budget".into()
        }))
    }));
    let back = query_from_wire(&wire).unwrap();
    assert_eq!(back, query);
    assert_eq!(back.ranking_terms(), query.ranking_terms());
    assert!(!back.ranking_terms().is_empty());
    let text = |text: String| p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode { text })),
    };
    // A text node holds at most 16,384 bytes; one without terms leaves the tree, and a tree
    // left empty is invalid.
    assert!(query_from_wire(&text("retry ".repeat(2730))).is_ok());
    assert!(matches!(
        query_from_wire(&text("r".repeat(q::MAX_TEXT_NODE_BYTES + 1))),
        Err(MappingError::Query(q::ValidateError::TooLong))
    ));
    assert!(query_from_wire(&text(String::new())).is_err());
    let filler = query_from_wire(&p::SearchAst {
        node: Some(p::search_ast::Node::AndNode(p::BooleanNode {
            children: vec![text("the".into()), corpus::literal(None)],
        })),
    })
    .unwrap();
    assert!(matches!(filler.ast(), q::SearchAst::Literal { .. }));
}
#[test]
fn roundtrip_match_all() {
    let q = query_from_wire(&p::SearchAst {
        node: Some(p::search_ast::Node::MatchAll(p::MatchAllNode {})),
    })
    .unwrap();
    assert_eq!(q.ast(), &q::SearchAst::MatchAll);
}
#[test]
fn roundtrip_complex() {
    let query = q::PreparedQuery::new(q::SearchAst::And(vec![
        q::SearchAst::Literal {
            text: "HttpClient".into(),
            field: None,
            case_mode: corfedo_query::CaseMode::No,
        },
        q::SearchAst::Not(Box::new(q::SearchAst::Filter(q::FilterAst::Language(
            "csharp".into(),
        )))),
        q::SearchAst::Literal {
            text: "handle request".into(),
            field: None,
            case_mode: q::CaseMode::No,
        },
        q::SearchAst::Filter(q::FilterAst::SymbolKind(q::SymbolKind::Function)),
    ]))
    .unwrap();
    assert_eq!(query_from_wire(&query_to_wire(&query)).unwrap(), query);
}

#[test]
fn roundtrip_symbol_name_contains() {
    matcher_roundtrip(q::SymbolNameMatcher::Contains {
        text: "Login".into(),
        case_mode: corfedo_query::CaseMode::No,
    });
}
#[test]
fn roundtrip_symbol_name_equals() {
    matcher_roundtrip(q::SymbolNameMatcher::Equals {
        text: "download".into(),
        case_mode: corfedo_query::CaseMode::Yes,
    });
}
#[test]
fn roundtrip_symbol_name_regex() {
    matcher_roundtrip(q::SymbolNameMatcher::Regex {
        pattern: "^Test_".into(),
        case_mode: corfedo_query::CaseMode::Yes,
    });
}
fn matcher_roundtrip(m: q::SymbolNameMatcher) {
    let query = q::PreparedQuery::new(q::SearchAst::Filter(q::FilterAst::SymbolName(m))).unwrap();
    assert_eq!(query_from_wire(&query_to_wire(&query)).unwrap(), query);
}
fn symbol_filter(kinds: &[p::SymbolKind], excluded: &[p::SymbolKind]) -> p::SearchAst {
    p::SearchAst {
        node: Some(p::search_ast::Node::Filter(p::FilterNode {
            kind: Some(p::filter_node::Kind::Symbol(p::SymbolFilter {
                name: Some(p::SymbolNameMatcher {
                    matcher: Some(p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
                        text: "route".into(),
                        case_mode: p::CaseMode::No as i32,
                    })),
                }),
                kinds: kinds.iter().map(|k| *k as i32).collect(),
                excluded_kinds: excluded.iter().map(|k| *k as i32).collect(),
            })),
        })),
    }
}
#[test]
fn symbol_filter_kinds_are_listed_kinds_without_excluded_ones() {
    use p::SymbolKind::{Class, Enum, Function};
    let kinds = |kinds, excluded| match query_from_wire(&symbol_filter(kinds, excluded))
        .unwrap()
        .ast()
    {
        q::SearchAst::Filter(q::FilterAst::Symbol { kinds, .. }) => {
            kinds.iter().collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(kinds(&[Enum], &[]), [q::SymbolKind::Enum]);
    assert_eq!(kinds(&[Enum, Class], &[Class]), [q::SymbolKind::Enum]);
    assert_eq!(kinds(&[], &[]), q::SymbolKind::ALL);
    let all_but_enum = kinds(&[], &[Enum]);
    assert_eq!(all_but_enum.len(), 14);
    assert!(!all_but_enum.contains(&q::SymbolKind::Enum));
    assert!(kinds(&[Function], &[Function]).is_empty());
    for (kinds, excluded) in [
        (&[Enum, Enum][..], &[][..]),
        (&[], &[Class, Class]),
        (&[p::SymbolKind::Unspecified], &[]),
        (&[p::SymbolKind::Impl], &[]),
        (&[], &[p::SymbolKind::Impl]),
    ] {
        assert!(query_from_wire(&symbol_filter(kinds, excluded)).is_err());
    }
    let mut unnamed = symbol_filter(&[Enum], &[]);
    if let Some(p::search_ast::Node::Filter(p::FilterNode {
        kind: Some(p::filter_node::Kind::Symbol(f)),
    })) = &mut unnamed.node
    {
        f.name = None;
    }
    assert!(query_from_wire(&unnamed).is_err());
}
#[test]
fn roundtrip_symbol_filter() {
    for kinds in [
        q::SymbolKinds::NONE.with(q::SymbolKind::Enum),
        q::SymbolKinds::ALL.without(q::SymbolKind::Enum),
        q::SymbolKinds::ALL,
        q::SymbolKinds::NONE,
    ] {
        let query = q::PreparedQuery::new(q::SearchAst::Filter(q::FilterAst::Symbol {
            name: q::SymbolNameMatcher::Regex {
                pattern: "^Route".into(),
                case_mode: q::CaseMode::Yes,
            },
            kinds,
        }))
        .unwrap();
        assert_eq!(query_from_wire(&query_to_wire(&query)).unwrap(), query);
    }
}
#[test]
fn roundtrip_kind_and_name_compose() {
    let query = q::PreparedQuery::new(q::SearchAst::And(vec![
        q::SearchAst::Filter(q::FilterAst::SymbolKind(q::SymbolKind::Class)),
        q::SearchAst::Filter(q::FilterAst::SymbolName(q::SymbolNameMatcher::Contains {
            text: "Login".into(),
            case_mode: corfedo_query::CaseMode::No,
        })),
    ]))
    .unwrap();
    assert_eq!(query_from_wire(&query_to_wire(&query)).unwrap(), query);
}
#[test]
fn corpus_serialization_preserves_unknown_enum_and_optional_zero() {
    for (name, case) in corpus::cases() {
        assert_eq!(case.decode_like(&case.encode()), case, "{name}");
    }
}

#[test]
fn lease_authority_and_completion_are_validated() {
    let lease = p::Lease {
        expires_at: Some(prost_types::Timestamp {
            seconds: 1_800_000_000,
            nanos: 0,
        }),
    };
    assert!(m::BuildLease::try_from(&lease).is_ok());
    let mut invalid = lease;
    invalid.expires_at.as_mut().unwrap().nanos = 1_000_000_000;
    assert!(m::BuildLease::try_from(&invalid).is_err());
    invalid = lease;
    invalid.expires_at = None;
    assert!(m::BuildLease::try_from(&invalid).is_err());
    let mut a = corpus::authority();
    assert!(m::AttemptAuthority::try_from(&a).is_ok());
    a.node = None;
    assert!(m::AttemptAuthority::try_from(&a).is_err());
    for (name, case) in corpus::cases() {
        if let corpus::Case::Completion(mut c) = case {
            assert!(m::BuildCompletion::try_from(&c).is_ok(), "{name}");
            c.outcome = None;
            assert!(m::BuildCompletion::try_from(&c).is_err());
        }
    }
    let mut c = p::CompleteBuildRequest {
        authority: Some(corpus::authority()),
        completion_id: corpus::uuid("51111111-2222-4333-8444-555555555555"),
        outcome: Some(p::complete_build_request::Outcome::Manifest(
            corpus::artifact(p::ArtifactKind::Shard),
        )),
    };
    assert!(m::BuildCompletion::try_from(&c).is_err());
    let mut manifest = corpus::artifact(p::ArtifactKind::BuildManifest);
    manifest
        .content
        .as_mut()
        .unwrap()
        .build
        .as_mut()
        .unwrap()
        .attempt = 3;
    c.outcome = Some(p::complete_build_request::Outcome::Manifest(manifest));
    assert!(m::BuildCompletion::try_from(&c).is_err());
    c.outcome = Some(p::complete_build_request::Outcome::Failure(
        p::BuildFailure {
            kind: 0,
            diagnostics: vec![],
        },
    ));
    assert!(m::BuildCompletion::try_from(&c).is_err());
}
#[test]
fn complete_manifest_mapping_checks_dataset_states_and_partitions() {
    let mut credentials = corpus::artifact(p::ArtifactKind::Credentials);
    credentials.artifact_id[15] ^= 1;
    credentials.location.as_mut().unwrap().key = "builds/credentials.corfedo".into();
    let mut manifest = p::BuildManifest {
        content: Some(corpus::content()),
        committed_at: Some(prost_types::Timestamp {
            seconds: 1_760_967_125,
            nanos: 0,
        }),
        artifacts: vec![
            corpus::artifact(p::ArtifactKind::Shard),
            credentials.clone(),
        ],
        dependencies: p::DatasetStatus::Disabled as i32,
        credentials: p::DatasetStatus::Empty as i32,
        diagnostic_counts: vec![],
        output_revision: 7,
    };
    let mapped = m::BuildManifest::try_from(&manifest).unwrap();
    assert_eq!(mapped.committed_at(), 1_760_967_125);
    assert_eq!(mapped.output_revision(), 7);
    manifest.committed_at.as_mut().unwrap().nanos = 1;
    assert!(m::BuildManifest::try_from(&manifest).is_err());
    manifest.committed_at = None;
    assert!(m::BuildManifest::try_from(&manifest).is_err());
    manifest.committed_at = Some(prost_types::Timestamp {
        seconds: 1_760_967_125,
        nanos: 0,
    });
    manifest.dependencies = p::DatasetStatus::Empty as i32;
    assert!(m::BuildManifest::try_from(&manifest).is_err());
    manifest.dependencies = p::DatasetStatus::Disabled as i32;
    manifest.credentials = p::DatasetStatus::Disabled as i32;
    assert!(m::BuildManifest::try_from(&manifest).is_err());
    manifest.credentials = p::DatasetStatus::Complete as i32;
    assert!(m::BuildManifest::try_from(&manifest).is_ok());
    let count = |code: &str, count| p::DiagnosticCount {
        code: code.into(),
        count,
    };
    manifest.diagnostic_counts = vec![count("binary-policy", 2), count("file-omitted", 1)];
    assert!(m::BuildManifest::try_from(&manifest).is_ok());
    for invalid in [
        vec![count("file-omitted", 1), count("binary-policy", 2)],
        vec![count("binary-policy", 1), count("binary-policy", 1)],
        vec![count("binary-policy", 0)],
        vec![count("", 1)],
    ] {
        manifest.diagnostic_counts = invalid;
        assert!(m::BuildManifest::try_from(&manifest).is_err());
    }
    manifest.diagnostic_counts = vec![];
    manifest.artifacts.pop();
    assert!(m::BuildManifest::try_from(&manifest).is_err());
    manifest.artifacts.push(credentials);
    manifest.artifacts[0].partition.as_mut().unwrap().count = 2;
    assert!(m::BuildManifest::try_from(&manifest).is_err());
}

#[test]
fn uuid_fields_require_non_nil_rfc_4122_bytes() {
    assert_eq!(
        corpus::content().tenant_id,
        vec![
            0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x43, 0x33, 0x84, 0x44, 0x55, 0x55, 0x55, 0x55,
            0x55, 0x55
        ]
    );
    for bytes in [vec![], vec![1; 15], vec![1; 17], vec![0; 16]] {
        let mut c = corpus::content();
        c.tenant_id = bytes.clone();
        assert!(m::ContentIdentity::try_from(&c).is_err());
        c = corpus::content();
        c.build.as_mut().unwrap().build_id = bytes.clone().into();
        assert!(m::ContentIdentity::try_from(&c).is_err());
        let mut n = corpus::node();
        n.incarnation = bytes.clone();
        assert!(m::NodeIdentity::try_from(&n).is_err());
        let mut a = corpus::artifact(p::ArtifactKind::Shard);
        a.artifact_id = bytes.clone();
        assert!(m::ArtifactReference::try_from(&a).is_err());
        assert!(
            m::ReadScope::try_from(&p::ReadScope {
                tenant_id: bytes.clone(),
                repository_ids: vec![1]
            })
            .is_err()
        );
        let completion = p::CompleteBuildRequest {
            authority: Some(corpus::authority()),
            completion_id: bytes,
            outcome: Some(p::complete_build_request::Outcome::Manifest(
                corpus::artifact(p::ArtifactKind::BuildManifest),
            )),
        };
        assert!(m::BuildCompletion::try_from(&completion).is_err());
    }
}
