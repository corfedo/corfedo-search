use corfedo_protocol::engine as p;
use prost::Message;

pub const TENANT: &str = "11111111-2222-4333-8444-555555555555";
pub const BUILD: &str = "21111111-2222-4333-8444-555555555555";
pub const ARTIFACT: &str = "31111111-2222-4333-8444-555555555555";
pub const INCARNATION: &str = "41111111-2222-4333-8444-555555555555";
pub fn uuid(value: &str) -> Vec<u8> {
    value
        .parse::<corfedo_model::BuildId>()
        .unwrap()
        .as_uuid()
        .as_bytes()
        .to_vec()
}
pub fn pin() -> p::BuildPin {
    p::BuildPin {
        repository_id: u64::MAX,
        build: content().build,
    }
}
pub fn position() -> p::FilePosition {
    p::FilePosition {
        repository_id: u64::MAX,
        partition: 0,
        file_ordinal: 0,
    }
}
fn file_position() -> corfedo_model::FilePosition {
    corfedo_model::FilePosition {
        repository_id: corfedo_model::RepositoryId::new(u64::MAX).unwrap(),
        partition: 0,
        file_ordinal: 0,
    }
}
/// The engine's order key of a search result of `projection` (file match or file name) at
/// [`position`].
pub fn search_order(projection: u8, relevance: i64, module_rank: u32) -> Vec<u8> {
    corfedo_search::order::ranked(
        projection,
        &corfedo_search::RankKey::new(
            relevance,
            module_rank,
            corfedo_search::HitIdentity {
                file: file_position(),
            },
        ),
    )
}
/// The engine's order key of a declaration hit of relevance 5 at [`position`], symbol ordinal 3.
pub fn symbol_order() -> Vec<u8> {
    corfedo_search::order::symbol(&corfedo_search::SymbolRank {
        relevance: 5,
        identity: corfedo_search::SymbolIdentity {
            file: file_position(),
            ordinal: 3,
        },
    })
}
/// The engine's tally key of [`position`].
pub fn tally_order() -> Vec<u8> {
    corfedo_search::order::tally(&file_position())
}
/// Wire pins as `BuildPins`; every pin has a build with a 16-byte ID.
pub fn pins(pins: impl IntoIterator<Item = p::BuildPin>) -> p::BuildPins {
    let mut out = p::BuildPins::default();
    let mut ids = vec![];
    for pin in pins {
        let build = pin.build.expect("pinned build");
        assert_eq!(build.build_id.len(), 16, "build ID length");
        out.repository_ids.push(pin.repository_id);
        ids.extend_from_slice(&build.build_id);
        out.attempts.push(build.attempt);
    }
    out.build_ids = ids.into();
    out
}
pub fn content() -> p::ContentIdentity {
    p::ContentIdentity {
        tenant_id: uuid(TENANT),
        repository_id: u64::MAX,
        build: Some(p::BuildAttemptIdentity {
            build_id: uuid(BUILD).into(),
            attempt: 2,
        }),
        source_revision: "a".repeat(40),
    }
}
pub fn node() -> p::NodeIdentity {
    p::NodeIdentity {
        node_id: "node.eu-1".into(),
        incarnation: uuid(INCARNATION),
    }
}
pub fn artifact(kind: p::ArtifactKind) -> p::ArtifactReference {
    p::ArtifactReference {
        artifact_id: uuid(ARTIFACT),
        content: Some(content()),
        kind: kind as i32,
        format_version: 1,
        partition: (kind == p::ArtifactKind::Shard).then_some(p::Partition {
            ordinal: 0,
            count: 1,
        }),
        sha256: (0..32).collect(),
        size_bytes: 1234,
        location: Some(p::StorageLocation {
            backend: "local".into(),
            key: "builds/my artifact.corfedo".into(),
        }),
        resident_bytes: if kind == p::ArtifactKind::Shard {
            65_536
        } else {
            0
        },
    }
}
pub fn literal(field: Option<i32>) -> p::SearchAst {
    p::SearchAst {
        node: Some(p::search_ast::Node::Literal(p::LiteralNode {
            text: "HttpClient".into(),
            field,
            case_mode: p::CaseMode::Yes as i32,
        })),
    }
}
pub fn authority() -> p::AttemptAuthority {
    p::AttemptAuthority {
        node: Some(node()),
        build: content().build,
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum Case {
    BuildPin(p::BuildPin),
    FilePosition(p::FilePosition),
    HydrateRequest(p::HydrateRequest),
    HydrateResponse(p::HydrateResponse),
    ListTreeRequest(p::ListTreeRequest),
    ListTreeResponse(p::ListTreeResponse),
    SearchResponse(p::SearchResponse),

    Registration(p::RegisterNodeRequest),
    RegistrationResponse(p::RegisterNodeResponse),
    Content(p::ContentIdentity),
    Lease(p::Lease),
    Node(p::NodeIdentity),
    Artifact(p::ArtifactReference),
    Scope(p::ReadScope),
    Query(p::SearchAst),
    Completion(p::CompleteBuildRequest),
    CompletionResponse(p::CompleteBuildResponse),
    Diagnostic(p::Diagnostic),
    Assignment(p::AssignmentSnapshot),
    Indexer(p::IndexerActivity),
    File(p::ReadFileRequest),
    SearchRequest(p::SearchRequest),
    SearchPage(p::SearchPage),
    ModuleStatisticsRequest(p::ModuleStatisticsRequest),
    ModuleStatisticsResponse(p::ModuleStatisticsResponse),
    RankModulesRequest(p::RankModulesRequest),
    RankModulesResponse(p::RankModulesResponse),
    TallyRequest(p::TallyRequest),
    TallyResponse(p::TallyResponse),
    SymbolLookupRequest(p::SymbolLookupRequest),
    SymbolLookupResponse(p::SymbolLookupResponse),
    FindUsagesResponse(p::FindUsagesResponse),
    Chunk(p::ReadChunksResponse),
    Symbol(p::SymbolRecord),
    Summary(p::ExecutionSummary),
    BuildAssignment(p::BuildAssignment),
    Readiness(p::ReportReadinessRequest),
    Manifest(p::BuildManifest),
    Part(p::AssignmentPart),
    ReadinessPart(p::ReadinessPart),
}
impl Case {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::BuildPin(v) => v.encode_to_vec(),
            Self::FilePosition(v) => v.encode_to_vec(),
            Self::HydrateRequest(v) => v.encode_to_vec(),
            Self::HydrateResponse(v) => v.encode_to_vec(),
            Self::ListTreeRequest(v) => v.encode_to_vec(),
            Self::ListTreeResponse(v) => v.encode_to_vec(),
            Self::SearchResponse(v) => v.encode_to_vec(),
            Self::Registration(v) => v.encode_to_vec(),
            Self::RegistrationResponse(v) => v.encode_to_vec(),
            Self::Content(v) => v.encode_to_vec(),
            Self::Lease(v) => v.encode_to_vec(),
            Self::Node(v) => v.encode_to_vec(),
            Self::Artifact(v) => v.encode_to_vec(),
            Self::Scope(v) => v.encode_to_vec(),
            Self::Query(v) => v.encode_to_vec(),
            Self::Completion(v) => v.encode_to_vec(),
            Self::CompletionResponse(v) => v.encode_to_vec(),
            Self::Diagnostic(v) => v.encode_to_vec(),
            Self::Assignment(v) => v.encode_to_vec(),
            Self::Indexer(v) => v.encode_to_vec(),
            Self::File(v) => v.encode_to_vec(),
            Self::SearchRequest(v) => v.encode_to_vec(),
            Self::SearchPage(v) => v.encode_to_vec(),
            Self::ModuleStatisticsRequest(v) => v.encode_to_vec(),
            Self::ModuleStatisticsResponse(v) => v.encode_to_vec(),
            Self::RankModulesRequest(v) => v.encode_to_vec(),
            Self::RankModulesResponse(v) => v.encode_to_vec(),
            Self::TallyRequest(v) => v.encode_to_vec(),
            Self::TallyResponse(v) => v.encode_to_vec(),
            Self::SymbolLookupRequest(v) => v.encode_to_vec(),
            Self::SymbolLookupResponse(v) => v.encode_to_vec(),
            Self::FindUsagesResponse(v) => v.encode_to_vec(),
            Self::Chunk(v) => v.encode_to_vec(),
            Self::Symbol(v) => v.encode_to_vec(),
            Self::Summary(v) => v.encode_to_vec(),
            Self::BuildAssignment(v) => v.encode_to_vec(),
            Self::Readiness(v) => v.encode_to_vec(),
            Self::Manifest(v) => v.encode_to_vec(),
            Self::Part(v) => v.encode_to_vec(),
            Self::ReadinessPart(v) => v.encode_to_vec(),
        }
    }
    pub fn decode_like(&self, bytes: &[u8]) -> Self {
        match self {
            Self::BuildPin(_) => Self::BuildPin(p::BuildPin::decode(bytes).unwrap()),
            Self::FilePosition(_) => Self::FilePosition(p::FilePosition::decode(bytes).unwrap()),
            Self::HydrateRequest(_) => {
                Self::HydrateRequest(p::HydrateRequest::decode(bytes).unwrap())
            }
            Self::HydrateResponse(_) => {
                Self::HydrateResponse(p::HydrateResponse::decode(bytes).unwrap())
            }
            Self::ListTreeRequest(_) => {
                Self::ListTreeRequest(p::ListTreeRequest::decode(bytes).unwrap())
            }
            Self::ListTreeResponse(_) => {
                Self::ListTreeResponse(p::ListTreeResponse::decode(bytes).unwrap())
            }
            Self::SearchResponse(_) => {
                Self::SearchResponse(p::SearchResponse::decode(bytes).unwrap())
            }
            Self::Registration(_) => {
                Self::Registration(p::RegisterNodeRequest::decode(bytes).unwrap())
            }
            Self::RegistrationResponse(_) => {
                Self::RegistrationResponse(p::RegisterNodeResponse::decode(bytes).unwrap())
            }
            Self::Content(_) => Self::Content(p::ContentIdentity::decode(bytes).unwrap()),
            Self::Lease(_) => Self::Lease(p::Lease::decode(bytes).unwrap()),
            Self::Node(_) => Self::Node(p::NodeIdentity::decode(bytes).unwrap()),
            Self::Artifact(_) => Self::Artifact(p::ArtifactReference::decode(bytes).unwrap()),
            Self::Scope(_) => Self::Scope(p::ReadScope::decode(bytes).unwrap()),
            Self::Query(_) => Self::Query(p::SearchAst::decode(bytes).unwrap()),
            Self::Completion(_) => {
                Self::Completion(p::CompleteBuildRequest::decode(bytes).unwrap())
            }
            Self::CompletionResponse(_) => {
                Self::CompletionResponse(p::CompleteBuildResponse::decode(bytes).unwrap())
            }
            Self::Diagnostic(_) => Self::Diagnostic(p::Diagnostic::decode(bytes).unwrap()),
            Self::Assignment(_) => Self::Assignment(p::AssignmentSnapshot::decode(bytes).unwrap()),
            Self::Indexer(_) => Self::Indexer(p::IndexerActivity::decode(bytes).unwrap()),
            Self::File(_) => Self::File(p::ReadFileRequest::decode(bytes).unwrap()),
            Self::SearchRequest(_) => Self::SearchRequest(p::SearchRequest::decode(bytes).unwrap()),
            Self::SearchPage(_) => Self::SearchPage(p::SearchPage::decode(bytes).unwrap()),
            Self::ModuleStatisticsRequest(_) => {
                Self::ModuleStatisticsRequest(p::ModuleStatisticsRequest::decode(bytes).unwrap())
            }
            Self::ModuleStatisticsResponse(_) => {
                Self::ModuleStatisticsResponse(p::ModuleStatisticsResponse::decode(bytes).unwrap())
            }
            Self::RankModulesRequest(_) => {
                Self::RankModulesRequest(p::RankModulesRequest::decode(bytes).unwrap())
            }
            Self::RankModulesResponse(_) => {
                Self::RankModulesResponse(p::RankModulesResponse::decode(bytes).unwrap())
            }
            Self::TallyRequest(_) => Self::TallyRequest(p::TallyRequest::decode(bytes).unwrap()),
            Self::TallyResponse(_) => Self::TallyResponse(p::TallyResponse::decode(bytes).unwrap()),
            Self::SymbolLookupRequest(_) => {
                Self::SymbolLookupRequest(p::SymbolLookupRequest::decode(bytes).unwrap())
            }
            Self::SymbolLookupResponse(_) => {
                Self::SymbolLookupResponse(p::SymbolLookupResponse::decode(bytes).unwrap())
            }
            Self::FindUsagesResponse(_) => {
                Self::FindUsagesResponse(p::FindUsagesResponse::decode(bytes).unwrap())
            }
            Self::Chunk(_) => Self::Chunk(p::ReadChunksResponse::decode(bytes).unwrap()),
            Self::Symbol(_) => Self::Symbol(p::SymbolRecord::decode(bytes).unwrap()),
            Self::Summary(_) => Self::Summary(p::ExecutionSummary::decode(bytes).unwrap()),
            Self::BuildAssignment(_) => {
                Self::BuildAssignment(p::BuildAssignment::decode(bytes).unwrap())
            }
            Self::Readiness(_) => {
                Self::Readiness(p::ReportReadinessRequest::decode(bytes).unwrap())
            }
            Self::Manifest(_) => Self::Manifest(p::BuildManifest::decode(bytes).unwrap()),
            Self::Part(_) => Self::Part(p::AssignmentPart::decode(bytes).unwrap()),
            Self::ReadinessPart(_) => Self::ReadinessPart(p::ReadinessPart::decode(bytes).unwrap()),
        }
    }
}
pub fn cases() -> Vec<(String, Case)> {
    use p::search_ast::Node;
    let mut cases = vec![
        (
            "runtime-build-assignment".into(),
            Case::BuildAssignment(p::BuildAssignment {
                content: Some(content()),
                lease: Some(p::Lease {
                    expires_at: Some(prost_types::Timestamp {
                        seconds: 1_800_000_000,
                        nanos: 0,
                    }),
                }),
                clone_configuration: Some(p::CloneConfiguration {
                    url: "https://example.invalid/corfedo.git".into(),
                    fetch_ref: Some("refs/heads/main".into()),
                    credential: Some(p::CloneCredential {
                        method: Some(p::clone_credential::Method::HttpBasic(
                            p::HttpBasicCredential {
                                username: "fixture-user".into(),
                                password: "fixture-token".into(),
                            },
                        )),
                        expires_at: Some(prost_types::Timestamp {
                            seconds: 1_800_000_000,
                            nanos: 0,
                        }),
                    }),
                }),
                policy: Some(p::ExtractionPolicy {
                    base_excludes: vec!["**/.git/**".into()],
                    exclude_overrides: vec!["**/generated/**".into()],
                    include_overrides: vec!["src/keep.rs".into()],
                    include_dependency_files: true,
                    max_file_bytes: 1024,
                    max_dependency_file_bytes: 2048,
                    max_partition_bytes: 8192,
                    identifier_budget_per_module: 4096,
                    import_budget_per_module: 4096,
                    dependencies_enabled: true,
                    mask_credentials: true,
                    stored_patterns: vec!["**/*.lock".into()],
                    dense_min_file_bytes: 32 * 1024,
                    dense_long_line_bytes: 20_000,
                    dense_long_line_percent: 30,
                    dense_encoded_percent: 30,
                }),
                repository_name: "corfedo/service".into(),
                output_backend: "local".into(),
                output_key_prefix: "builds/attempt".into(),
                max_output_bytes: 0,
                credential_fingerprint_key: (0..32).collect(),
            }),
        ),
        (
            "runtime-assignment-part".into(),
            Case::Part(p::AssignmentPart {
                node: Some(node()),
                snapshot_revision: 14,
                part: 1,
                part_count: 5,
                search: vec![p::SearchPlacement {
                    artifact: Some(artifact(p::ArtifactKind::Shard)),
                    assignment_revision: u64::MAX,
                }],
            }),
        ),
        (
            "runtime-readiness-part".into(),
            Case::ReadinessPart(p::ReadinessPart {
                node: Some(node()),
                snapshot_revision: 14,
                artifacts: vec![p::ArtifactReadiness {
                    artifact_id: artifact(p::ArtifactKind::Shard).artifact_id,
                    assignment_revision: u64::MAX,
                    state: p::PlacementState::Failed as i32,
                    diagnostics: vec![p::Diagnostic {
                        code: "load-memory-capacity".into(),
                        message: "waiting for loaded data to free memory".into(),
                        path: None,
                    }],
                }],
                refusal: Some(p::AssignmentRefusal {
                    snapshot_revision: 15,
                    diagnostic: Some(p::Diagnostic {
                        code: "invalid-assignment".into(),
                        message: "invalid assignment".into(),
                        path: None,
                    }),
                }),
            }),
        ),
        (
            "runtime-assignment-refused".into(),
            Case::Readiness(p::ReportReadinessRequest {
                node: Some(node()),
                snapshot_revision: 13,
                artifacts: vec![],
                refusal: Some(p::AssignmentRefusal {
                    snapshot_revision: 14,
                    diagnostic: Some(p::Diagnostic {
                        code: "authority-capacity".into(),
                        message: "authority records exceed the node's capacity".into(),
                        path: None,
                    }),
                }),
            }),
        ),
        ("content".into(), Case::Content(content())),
        (
            "lease".into(),
            Case::Lease(p::Lease {
                expires_at: Some(prost_types::Timestamp {
                    seconds: 1_800_000_000,
                    nanos: 1234,
                }),
            }),
        ),
        ("node".into(), Case::Node(node())),
        (
            "artifact".into(),
            Case::Artifact(artifact(p::ArtifactKind::Shard)),
        ),
        (
            "scope-empty".into(),
            Case::Scope(p::ReadScope {
                tenant_id: uuid(TENANT),
                repository_ids: vec![],
            }),
        ),
        (
            "scope-wide".into(),
            Case::Scope(p::ReadScope {
                tenant_id: uuid(TENANT),
                repository_ids: vec![1, u64::MAX],
            }),
        ),
        (
            "query-all".into(),
            Case::Query(p::SearchAst {
                node: Some(Node::MatchAll(p::MatchAllNode {})),
            }),
        ),
        ("query-literal-absent".into(), Case::Query(literal(None))),
        (
            "query-literal-content".into(),
            Case::Query(literal(Some(p::QueryField::Content as i32))),
        ),
        ("query-literal-zero".into(), Case::Query(literal(Some(0)))),
        (
            "query-literal-unknown".into(),
            Case::Query(literal(Some(999))),
        ),
        (
            "query-regex".into(),
            Case::Query(p::SearchAst {
                node: Some(Node::Regex(p::RegexNode {
                    pattern: "^Test_".into(),
                    field: None,
                    case_mode: p::CaseMode::Yes as i32,
                })),
            }),
        ),
        (
            "query-complex".into(),
            Case::Query(p::SearchAst {
                node: Some(Node::AndNode(p::BooleanNode {
                    children: vec![
                        literal(None),
                        p::SearchAst {
                            node: Some(Node::NotNode(Box::new(p::NotNode {
                                inner: Some(Box::new(p::SearchAst {
                                    node: Some(Node::Filter(p::FilterNode {
                                        kind: Some(p::filter_node::Kind::Language("rust".into())),
                                    })),
                                })),
                            }))),
                        },
                    ],
                })),
            }),
        ),
        (
            "query-text".into(),
            Case::Query(p::SearchAst {
                node: Some(Node::AndNode(p::BooleanNode {
                    children: vec![
                        p::SearchAst {
                            node: Some(Node::Text(p::TextNode {
                                text: "retry budget".into(),
                            })),
                        },
                        p::SearchAst {
                            node: Some(Node::NotNode(Box::new(p::NotNode {
                                inner: Some(Box::new(p::SearchAst {
                                    node: Some(Node::Text(p::TextNode {
                                        text: "tests".into(),
                                    })),
                                })),
                            }))),
                        },
                        literal(None),
                    ],
                })),
            }),
        ),
        (
            "completion-success".into(),
            Case::Completion(p::CompleteBuildRequest {
                authority: Some(authority()),
                completion_id: uuid("51111111-2222-4333-8444-555555555555"),
                outcome: Some(p::complete_build_request::Outcome::Manifest(artifact(
                    p::ArtifactKind::BuildManifest,
                ))),
            }),
        ),
        (
            "completion-failure".into(),
            Case::Completion(p::CompleteBuildRequest {
                authority: Some(authority()),
                completion_id: uuid("51111111-2222-4333-8444-555555555555"),
                outcome: Some(p::complete_build_request::Outcome::Failure(
                    p::BuildFailure {
                        kind: p::BuildFailureKind::Storage as i32,
                        diagnostics: vec![p::Diagnostic {
                            code: "storage".into(),
                            message: "upload failed".into(),
                            path: None,
                        }],
                    },
                )),
            }),
        ),
        (
            "build-manifest".into(),
            Case::Manifest(p::BuildManifest {
                content: Some(content()),
                artifacts: vec![
                    artifact(p::ArtifactKind::Shard),
                    artifact(p::ArtifactKind::Credentials),
                ],
                dependencies: p::DatasetStatus::Disabled as i32,
                diagnostic_counts: vec![
                    p::DiagnosticCount {
                        code: "binary-policy".into(),
                        count: 3,
                    },
                    p::DiagnosticCount {
                        code: "file-omitted".into(),
                        count: 1,
                    },
                ],
                committed_at: Some(prost_types::Timestamp {
                    seconds: 1_760_967_125,
                    nanos: 0,
                }),
                credentials: p::DatasetStatus::Complete as i32,
                output_revision: 4,
            }),
        ),
        (
            "diagnostic-absent".into(),
            Case::Diagnostic(p::Diagnostic {
                code: "test".into(),
                message: "evidence".into(),
                path: None,
            }),
        ),
        (
            "diagnostic-present".into(),
            Case::Diagnostic(p::Diagnostic {
                code: "test".into(),
                message: "evidence".into(),
                path: Some("src/my file.rs".into()),
            }),
        ),
        (
            "assignment".into(),
            Case::Assignment(p::AssignmentSnapshot {
                node: Some(node()),
                search: vec![p::SearchPlacement {
                    artifact: Some(artifact(p::ArtifactKind::Shard)),
                    assignment_revision: 9,
                }],
                snapshot_revision: 10,
            }),
        ),
        (
            "indexer".into(),
            Case::Indexer(p::IndexerActivity {
                occupied_slots: 1,
                active_builds: vec![p::ActiveBuild {
                    build: content().build,
                    phase: p::BuildPhase::Indexing as i32,
                }],
            }),
        ),
        (
            "file-range".into(),
            Case::File(p::ReadFileRequest {
                scope: Some(p::ReadScope {
                    tenant_id: uuid(TENANT),
                    repository_ids: vec![u64::MAX],
                }),
                file: None,
                range: Some(p::read_file_request::Range::Bytes(p::ByteRange {
                    start: 0,
                    end: 123,
                })),
                max_bytes: 123,
            }),
        ),
        (
            "file-lines".into(),
            Case::File(p::ReadFileRequest {
                file: Some(p::FileReference {
                    build: Some(pin()),
                    path: "src/My File.rs".into(),
                }),
                range: Some(p::read_file_request::Range::Lines(p::LineRange {
                    start: 1,
                    end: Some(u32::MAX),
                })),
                max_bytes: 123,
                ..Default::default()
            }),
        ),
    ];
    for mode in 0..=2 {
        cases.push((
            format!("query-case-{mode}"),
            Case::Query(p::SearchAst {
                node: Some(Node::Literal(p::LiteralNode {
                    text: "handle request".into(),
                    field: None,
                    case_mode: mode,
                })),
            }),
        ));
    }
    for kind in 1..=13 {
        cases.push((
            format!("query-kind-{kind}"),
            Case::Query(p::SearchAst {
                node: Some(Node::Filter(p::FilterNode {
                    kind: Some(p::filter_node::Kind::SymbolKind(kind)),
                })),
            }),
        ));
    }
    for (name, matcher) in [
        (
            "contains",
            p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
                text: "Login".into(),
                case_mode: p::CaseMode::No as i32,
            }),
        ),
        (
            "equals",
            p::symbol_name_matcher::Matcher::ExactMatch(p::TextMatcher {
                text: "download".into(),
                case_mode: p::CaseMode::Yes as i32,
            }),
        ),
        (
            "regex",
            p::symbol_name_matcher::Matcher::Regex(p::TextMatcher {
                text: "^Test_".into(),
                case_mode: p::CaseMode::Yes as i32,
            }),
        ),
        (
            "words",
            p::symbol_name_matcher::Matcher::Words(p::NameWords {
                words: vec!["discount".into(), "policy".into()],
                phrase: true,
            }),
        ),
    ] {
        cases.push((
            format!("query-symbol-{name}"),
            Case::Query(p::SearchAst {
                node: Some(Node::Filter(p::FilterNode {
                    kind: Some(p::filter_node::Kind::SymbolName(p::SymbolNameMatcher {
                        matcher: Some(matcher),
                    })),
                })),
            }),
        ));
    }
    cases.push((
        "query-symbol-kinds".into(),
        Case::Query(p::SearchAst {
            node: Some(Node::Filter(p::FilterNode {
                kind: Some(p::filter_node::Kind::Symbol(p::SymbolFilter {
                    name: Some(p::SymbolNameMatcher {
                        matcher: Some(p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
                            text: "route".into(),
                            case_mode: p::CaseMode::No as i32,
                        })),
                    }),
                    kinds: vec![p::SymbolKind::Enum as i32, p::SymbolKind::Class as i32],
                    excluded_kinds: vec![p::SymbolKind::Class as i32],
                })),
            })),
        }),
    ));
    for role in [p::NodeRole::Search, p::NodeRole::Indexer] {
        let capacity = if role == p::NodeRole::Search {
            p::register_node_request::Capacity::Search(p::SearchCapacity {
                managed_memory_bytes: 1024,
                max_disk_bytes: 2048,
                max_concurrent_loads: 2,
                max_assignments: 16_384,
                max_artifact_bytes: 4096,
                min_output_revision: 15,
            })
        } else {
            p::register_node_request::Capacity::Indexer(p::IndexerCapabilities {
                slots: 2,
                max_build_memory_bytes: 1024,
                cache_id: uuid("33333333-3333-4333-8333-333333333333"),
                output_revision: 4,
            })
        };
        cases.push((
            format!("registration-{}", role as i32),
            Case::Registration(p::RegisterNodeRequest {
                node: Some(node()),
                role: role as i32,
                engine_release: "0.0.1".into(),
                supported_protocol_versions: vec![1, 2],
                advertised_endpoint: String::new(),
                supported_artifact_formats: vec![1, 3],
                storage_backends: vec!["local".into()],
                capacity: Some(capacity),
                zone: "eu-central-1a".into(),
            }),
        ));
    }
    cases.push((
        "registration-absent".into(),
        Case::Registration(p::RegisterNodeRequest::default()),
    ));
    cases.push((
        "registration-accepted".into(),
        Case::RegistrationResponse(p::RegisterNodeResponse {
            decision: p::LifecycleDecision::Accepted as i32,
            heartbeat_interval_ms: 5000,
            selection: Some(p::EngineCompatibilitySelection {
                protocol_version: 1,
                artifact_format: 1,
            }),
            rejection_reason: 0,
        }),
    ));
    for reason in 1..=5 {
        cases.push((
            format!("registration-rejected-{reason}"),
            Case::RegistrationResponse(p::RegisterNodeResponse {
                decision: p::LifecycleDecision::Rejected as i32,
                rejection_reason: reason,
                ..Default::default()
            }),
        ));
    }
    cases.extend(serving_cases());
    cases.extend(module_ranking_cases());
    for decision in [4, 5, 6, 7, 123] {
        cases.push((
            format!("completion-decision-{decision}"),
            Case::CompletionResponse(p::CompleteBuildResponse { decision }),
        ));
    }
    let Case::BuildAssignment(mut bounded) = cases
        .iter()
        .find(|(n, _)| n == "runtime-build-assignment")
        .unwrap()
        .1
        .clone()
    else {
        unreachable!()
    };
    bounded.max_output_bytes = u64::MAX;
    cases.push((
        "assignment-output-budget".into(),
        Case::BuildAssignment(bounded),
    ));
    let target = p::HydrateTarget {
        file: Some(position()),
        range: Some(p::ByteRange { start: 1, end: 3 }),
        symbol_ordinal: Some(0),
    };
    cases.extend([
        ("build-pin".into(), Case::BuildPin(pin())),
        ("file-position".into(), Case::FilePosition(position())),
        (
            "hydrate-request".into(),
            Case::HydrateRequest(p::HydrateRequest {
                scope: Some(p::ReadScope {
                    tenant_id: uuid(TENANT),
                    repository_ids: vec![u64::MAX],
                }),
                builds: Some(pins([pin()])),
                targets: vec![target],
                snippet_bytes: 128,
                budget: Some(p::ExecutionBudget {
                    deadline_ms: 5000,
                    max_work_units: 1000,
                }),
            }),
        ),
        (
            "hydrate-response".into(),
            Case::HydrateResponse(p::HydrateResponse {
                matches: vec![p::HydratedMatch {
                    status: p::ReadStatus::Found as i32,
                    target: Some(target),
                    path: "src/a.rs".into(),
                    snippet: "hi".into(),
                    symbol: None,
                    language: "rust".into(),
                }],
                execution: None,
            }),
        ),
        (
            "tree-request".into(),
            Case::ListTreeRequest(p::ListTreeRequest {
                build: Some(pin()),
                directory: "src".into(),
                page_size: 20,
                ..Default::default()
            }),
        ),
        (
            "tree-response".into(),
            Case::ListTreeResponse(p::ListTreeResponse {
                status: p::ReadStatus::Found as i32,
                entries: vec![p::TreeEntry {
                    path: "src/a.rs".into(),
                    directory: false,
                    size_bytes: 5,
                }],
                ..Default::default()
            }),
        ),
        (
            "missing-builds".into(),
            Case::SearchResponse(p::SearchResponse {
                result: Some(p::search_response::Result::MissingBuilds(
                    p::MissingSearchBuilds {},
                )),
            }),
        ),
        (
            "file-build-reference".into(),
            Case::File(p::ReadFileRequest {
                file: Some(p::FileReference {
                    build: Some(pin()),
                    path: "src/界/a b.rs".into(),
                }),
                max_bytes: 128,
                ..Default::default()
            }),
        ),
    ]);
    for length in [0, 15, 16, 17] {
        let mut invalid = pin();
        invalid.build.as_mut().unwrap().build_id = vec![0; length].into();
        cases.push((
            format!("invalid-build-uuid-{length}"),
            Case::BuildPin(invalid),
        ));
    }
    cases
}

fn serving_cases() -> Vec<(String, Case)> {
    let scope = p::ReadScope {
        tenant_id: uuid(TENANT),
        repository_ids: vec![u64::MAX],
    };
    let pin = pin();
    let budget = p::ExecutionBudget {
        deadline_ms: 5000,
        max_work_units: 1_000_000,
    };
    let summary = p::ExecutionSummary {
        work_units: 123,
        artifacts_examined: 2,
        partial_reasons: vec![
            p::PartialReason::FilePolicySkip as i32,
            p::PartialReason::OutputTruncated as i32,
        ],
        retained_results: 21,
        queue_us: 40,
        compute_us: 1_250,
    };
    let rank = search_order(corfedo_search::order::FILE_MATCH, 5, 100);
    vec![
        ("serving-summary".into(), Case::Summary(summary.clone())),
        (
            "serving-symbol".into(),
            Case::Symbol(p::SymbolRecord {
                ordinal: 0,
                name: "Alpha".into(),
                kind: p::SymbolKind::Function as i32,
                range: Some(p::ByteRange { start: 0, end: 3 }),
                parent_ordinal: None,
                start_line: 1,
                end_line: 1,
            }),
        ),
        (
            "serving-search-request".into(),
            Case::SearchRequest(p::SearchRequest {
                scope: Some(scope.clone()),
                query: Some(literal(None)),
                options: Some(p::SearchOptions {
                    page_size: 20,
                    snippet_bytes: 1024,
                    max_file_bytes: 1048576,
                    result_type: None,
                    max_ranges_per_hit: None,
                }),
                budget: Some(budget),
                builds: Some(pins([pin.clone()])),
                after: rank.clone(),
                module_ranking: None,
            }),
        ),
        (
            "serving-search-page".into(),
            Case::SearchPage(p::SearchPage {
                result_type: p::SearchResultType::FileMatch as i32,
                results: vec![p::SearchResult {
                    result: Some(p::search_result::Result::File(Box::new(
                        p::FileSearchResult {
                            order: rank.clone(),
                            position: Some(position()),
                            file: Some(p::FileReference {
                                build: Some(pin.clone()),
                                path: "src/My File.rs".into(),
                            }),
                            file_length: 3,
                            language: "rust".into(),
                            content_match: Some(p::SearchContentMatch {
                                ranges: vec![p::ByteRange { start: 0, end: 3 }],
                                ranges_truncated: false,
                                chunks: vec![p::SourceChunk {
                                    range: Some(p::ByteRange { start: 0, end: 3 }),
                                    content: "jwt".into(),
                                    highlights: vec![p::ByteRange { start: 0, end: 3 }],
                                    start_line: 1,
                                    end_line: 1,
                                    cut_before: false,
                                    cut_after: false,
                                }],
                                chunks_truncated: false,
                            }),
                        },
                    ))),
                }],
                execution: Some(summary.clone()),
                next: rank,
                unsearched_texts: vec!["fn".into(), "the é".into()],
                module_ranking: p::ModuleRankingSource::Unspecified as i32,
            }),
        ),
        (
            "serving-search-no-progress".into(),
            Case::SearchResponse(p::SearchResponse {
                result: Some(p::search_response::Result::NoProgress(
                    p::NoSearchProgress {
                        reason: p::PartialReason::OutputTruncated as i32,
                        execution: Some(summary.clone()),
                    },
                )),
            }),
        ),
        (
            "serving-search-invalid-query".into(),
            Case::SearchResponse(p::SearchResponse {
                result: Some(p::search_response::Result::InvalidQuery(p::InvalidQuery {
                    reason: p::QueryError::NoTerms as i32,
                })),
            }),
        ),
        (
            "serving-tally-request".into(),
            Case::TallyRequest(p::TallyRequest {
                scope: Some(scope.clone()),
                query: Some(literal(Some(p::QueryField::Path as i32))),
                max_file_bytes: 1048576,
                budget: Some(budget),
                builds: Some(pins([pin.clone()])),
                after: tally_order(),
            }),
        ),
        (
            "serving-tally-step".into(),
            Case::TallyResponse(p::TallyResponse {
                result: Some(p::tally_response::Result::Step(p::TallyStep {
                    files: 5003,
                    repositories: vec![
                        p::RepositoryTally {
                            repository_id: 1,
                            files: 3,
                        },
                        p::RepositoryTally {
                            repository_id: u64::MAX,
                            files: 5000,
                        },
                    ],
                    languages: vec![
                        p::LanguageTally {
                            language: "c++".into(),
                            files: 1,
                        },
                        p::LanguageTally {
                            language: "rust".into(),
                            files: 5002,
                        },
                    ],
                    next: tally_order(),
                    execution: Some(p::ExecutionSummary {
                        partial_reasons: vec![p::PartialReason::WorkLimit as i32],
                        ..summary.clone()
                    }),
                    next_repository_id: u64::MAX,
                    unsearched_texts: vec!["fn".into()],
                })),
            }),
        ),
        (
            "serving-tally-no-progress".into(),
            Case::TallyResponse(p::TallyResponse {
                result: Some(p::tally_response::Result::NoProgress(p::NoSearchProgress {
                    reason: p::PartialReason::Deadline as i32,
                    execution: Some(summary.clone()),
                })),
            }),
        ),
        (
            "serving-tally-missing-builds".into(),
            Case::TallyResponse(p::TallyResponse {
                result: Some(p::tally_response::Result::MissingBuilds(
                    p::MissingSearchBuilds {},
                )),
            }),
        ),
        (
            "serving-tally-invalid-query".into(),
            Case::TallyResponse(p::TallyResponse {
                result: Some(p::tally_response::Result::InvalidQuery(p::InvalidQuery {
                    reason: p::QueryError::InvalidRegex as i32,
                })),
            }),
        ),
        (
            "serving-lookup-request".into(),
            Case::SymbolLookupRequest(p::SymbolLookupRequest {
                scope: Some(scope.clone()),
                builds: Some(pins([pin.clone()])),
                name: Some(p::SymbolNameMatcher {
                    matcher: Some(p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
                        text: "Login".into(),
                        case_mode: p::CaseMode::No as i32,
                    })),
                }),
                kind: Some(p::SymbolKind::Class as i32),
                path_regex: Some("^src/".into()),
                page_size: 20,
                max_file_bytes: 1048576,
                budget: Some(budget),
                language: Some("rust".into()),
                after: symbol_order(),
            }),
        ),
        (
            "serving-lookup-page".into(),
            Case::SymbolLookupResponse(p::SymbolLookupResponse {
                result: Some(p::symbol_lookup_response::Result::Page(
                    p::SymbolLookupPage {
                        hits: vec![p::SymbolLookupHit {
                            target: Some(p::HydrateTarget {
                                file: Some(position()),
                                range: Some(p::ByteRange { start: 1, end: 3 }),
                                symbol_ordinal: Some(3),
                            }),
                            order: symbol_order(),
                        }],
                        totals: Some(p::DeclarationTotals {
                            declarations: 5003,
                            repositories: vec![
                                p::RepositoryDeclarations {
                                    repository_id: 1,
                                    declarations: 3,
                                },
                                p::RepositoryDeclarations {
                                    repository_id: u64::MAX,
                                    declarations: 5000,
                                },
                            ],
                            languages: vec![
                                p::LanguageDeclarations {
                                    language: "c++".into(),
                                    declarations: 1,
                                },
                                p::LanguageDeclarations {
                                    language: "rust".into(),
                                    declarations: 5002,
                                },
                            ],
                        }),
                        execution: Some(summary.clone()),
                        has_more: true,
                    },
                )),
            }),
        ),
        (
            "serving-lookup-invalid-query".into(),
            Case::SymbolLookupResponse(p::SymbolLookupResponse {
                result: Some(p::symbol_lookup_response::Result::InvalidQuery(
                    p::InvalidQuery {
                        reason: p::QueryError::NameWordCount as i32,
                    },
                )),
            }),
        ),
        (
            "serving-usages-invalid-query".into(),
            Case::FindUsagesResponse(p::FindUsagesResponse {
                result: Some(p::find_usages_response::Result::InvalidQuery(
                    p::InvalidQuery {
                        reason: p::QueryError::InvalidRegex as i32,
                    },
                )),
            }),
        ),
        (
            "serving-chunks".into(),
            Case::Chunk(p::ReadChunksResponse {
                status: p::ReadStatus::Found as i32,
                chunks: vec![p::SourceChunk {
                    range: Some(p::ByteRange { start: 0, end: 11 }),
                    start_line: 1,
                    end_line: 1,
                    content: "My File.rs\n".into(),
                    highlights: vec![p::ByteRange { start: 0, end: 2 }],
                    cut_before: false,
                    cut_after: false,
                }],
                truncated: false,
                execution: Some(summary),
            }),
        ),
    ]
}

/// The engine's module order key of a module of repository `u64::MAX` in `src/界` with score 0.75.
pub fn module_order() -> Vec<u8> {
    corfedo_search::order::module(&corfedo_discovery::RankedModule {
        key: corfedo_discovery::ModuleKey {
            repository_id: corfedo_model::RepositoryId::new(u64::MAX).unwrap(),
            directory: "src/界".into(),
        },
        score: 0.75,
    })
}

/// The module ranking rounds and a search with a supplied ranking, which an empty list keeps
/// present.
fn module_ranking_cases() -> Vec<(String, Case)> {
    let scope = p::ReadScope {
        tenant_id: uuid(TENANT),
        repository_ids: vec![u64::MAX],
    };
    let budget = p::ExecutionBudget {
        deadline_ms: 5000,
        max_work_units: 1_000_000,
    };
    let query = p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode {
            text: "retry budget".into(),
        })),
    };
    let summary = p::ExecutionSummary {
        work_units: 77,
        ..Default::default()
    };
    let part = p::ModuleStatisticsPart {
        revision: 1,
        terms_digest: (0..32).collect(),
        modules: 1_204_311,
        field_tokens: vec![48_120_774, 9_310_552, 131_027_118, u64::MAX],
        document_frequencies: vec![9_812, 1_377, 40_219, 2_904, 0, 12, 3, 0],
        names: vec![p::RepositoryNameMatch {
            repository_id: u64::MAX,
            namespace: "acme/платформа".into(),
            leaf: true,
            covered: 2,
        }],
    };
    let search = |ranking: Option<Vec<p::ModuleRank>>| p::SearchRequest {
        scope: Some(scope.clone()),
        query: Some(query.clone()),
        options: Some(p::SearchOptions {
            page_size: 20,
            snippet_bytes: 1024,
            max_file_bytes: 1048576,
            result_type: None,
            max_ranges_per_hit: None,
        }),
        budget: Some(budget),
        builds: Some(pins([pin()])),
        after: vec![],
        module_ranking: ranking.map(|modules| p::ModuleRanking { modules }),
    };
    vec![
        (
            "module-search-ranked".into(),
            Case::SearchRequest(search(Some(vec![
                p::ModuleRank {
                    repository_id: u64::MAX,
                    directory: "src/界".into(),
                    rank: 0,
                },
                p::ModuleRank {
                    repository_id: u64::MAX,
                    directory: ".".into(),
                    rank: 99,
                },
            ]))),
        ),
        (
            "module-search-unranked".into(),
            Case::SearchRequest(search(Some(vec![]))),
        ),
        (
            "module-search-page".into(),
            Case::SearchPage(p::SearchPage {
                result_type: p::SearchResultType::FileMatch as i32,
                execution: Some(summary.clone()),
                module_ranking: p::ModuleRankingSource::Supplied as i32,
                ..Default::default()
            }),
        ),
        (
            "module-statistics-request".into(),
            Case::ModuleStatisticsRequest(p::ModuleStatisticsRequest {
                scope: Some(scope.clone()),
                query: Some(query.clone()),
                budget: Some(budget),
                builds: Some(pins([pin()])),
            }),
        ),
        (
            "module-statistics-response".into(),
            Case::ModuleStatisticsResponse(p::ModuleStatisticsResponse {
                result: Some(p::module_statistics_response::Result::Statistics(
                    p::ModuleStatisticsResult {
                        statistics: Some(part.clone()),
                        execution: Some(summary.clone()),
                    },
                )),
            }),
        ),
        (
            "module-statistics-missing-builds".into(),
            Case::ModuleStatisticsResponse(p::ModuleStatisticsResponse {
                result: Some(p::module_statistics_response::Result::MissingBuilds(
                    p::MissingSearchBuilds {},
                )),
            }),
        ),
        (
            "module-rank-request".into(),
            Case::RankModulesRequest(p::RankModulesRequest {
                scope: Some(scope),
                query: Some(query),
                budget: Some(budget),
                builds: Some(pins([pin()])),
                statistics: vec![part.clone(), part],
            }),
        ),
        (
            "module-rank-response".into(),
            Case::RankModulesResponse(p::RankModulesResponse {
                result: Some(p::rank_modules_response::Result::Candidates(
                    p::ModuleCandidates {
                        modules: vec![p::RankedModule {
                            order: module_order(),
                        }],
                        execution: Some(summary.clone()),
                    },
                )),
            }),
        ),
        (
            "module-rank-no-progress".into(),
            Case::RankModulesResponse(p::RankModulesResponse {
                result: Some(p::rank_modules_response::Result::NoProgress(
                    p::NoSearchProgress {
                        reason: p::PartialReason::WorkLimit as i32,
                        execution: Some(summary),
                    },
                )),
            }),
        ),
    ]
}
