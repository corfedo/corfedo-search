//! Validated transport-to-domain boundaries. No generated DTO belongs in a core API.
use crate::engine as p;
use corfedo_model as m;
use corfedo_query as q;

#[derive(Debug, thiserror::Error)]
pub enum MappingError {
    #[error("missing or invalid protocol field: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Model(#[from] m::ModelError),
    #[error(transparent)]
    Query(#[from] q::ValidateError),
}
fn required<'a, T>(value: &'a Option<T>, name: &'static str) -> Result<&'a T, MappingError> {
    value.as_ref().ok_or(MappingError::Invalid(name))
}

impl TryFrom<&p::BuildAttemptIdentity> for m::BuildAttemptIdentity {
    type Error = MappingError;
    fn try_from(v: &p::BuildAttemptIdentity) -> Result<Self, Self::Error> {
        Ok(Self {
            build_id: m::uuid_from_bytes(&v.build_id)?.try_into()?,
            attempt: m::BuildAttemptNumber::new(v.attempt)?,
        })
    }
}
impl From<&m::BuildAttemptIdentity> for p::BuildAttemptIdentity {
    fn from(v: &m::BuildAttemptIdentity) -> Self {
        Self {
            build_id: v.build_id.as_uuid().as_bytes().to_vec().into(),
            attempt: v.attempt.get(),
        }
    }
}
impl TryFrom<&p::NodeIdentity> for m::NodeIdentity {
    type Error = MappingError;
    fn try_from(v: &p::NodeIdentity) -> Result<Self, Self::Error> {
        Ok(Self {
            id: m::NodeId::new(v.node_id.clone())?,
            incarnation: m::uuid_from_bytes(&v.incarnation)?.try_into()?,
        })
    }
}
impl From<&m::NodeIdentity> for p::NodeIdentity {
    fn from(v: &m::NodeIdentity) -> Self {
        Self {
            node_id: v.id.as_str().into(),
            incarnation: v.incarnation.as_uuid().as_bytes().to_vec(),
        }
    }
}
impl TryFrom<&p::ContentIdentity> for m::ContentIdentity {
    type Error = MappingError;
    fn try_from(v: &p::ContentIdentity) -> Result<Self, Self::Error> {
        Ok(Self {
            tenant_id: m::uuid_from_bytes(&v.tenant_id)?.try_into()?,
            repository_id: m::RepositoryId::new(v.repository_id)?,
            build: required(&v.build, "build")?.try_into()?,
            revision: m::SourceRevision::new(v.source_revision.clone())?,
        })
    }
}
impl From<&m::ContentIdentity> for p::ContentIdentity {
    fn from(v: &m::ContentIdentity) -> Self {
        Self {
            tenant_id: v.tenant_id.as_uuid().as_bytes().to_vec(),
            repository_id: v.repository_id.get(),
            build: Some((&v.build).into()),
            source_revision: v.revision.as_str().into(),
        }
    }
}
impl TryFrom<&p::Partition> for m::Partition {
    type Error = MappingError;
    fn try_from(v: &p::Partition) -> Result<Self, Self::Error> {
        Ok(Self::new(v.ordinal, v.count)?)
    }
}
impl From<m::Partition> for p::Partition {
    fn from(v: m::Partition) -> Self {
        Self {
            ordinal: v.ordinal(),
            count: v.count(),
        }
    }
}
impl TryFrom<&p::ArtifactReference> for m::ArtifactReference {
    type Error = MappingError;
    fn try_from(v: &p::ArtifactReference) -> Result<Self, Self::Error> {
        let kind = match p::ArtifactKind::try_from(v.kind) {
            Ok(p::ArtifactKind::Shard) => m::ArtifactKind::Shard,
            Ok(p::ArtifactKind::Dependencies) => m::ArtifactKind::Dependencies,
            Ok(p::ArtifactKind::BuildManifest) => m::ArtifactKind::BuildManifest,
            Ok(p::ArtifactKind::Credentials) => m::ArtifactKind::Credentials,
            _ => return Err(MappingError::Invalid("artifact kind")),
        };
        let location = required(&v.location, "location")?;
        Ok(Self::new(
            m::uuid_from_bytes(&v.artifact_id)?.try_into()?,
            required(&v.content, "content")?.try_into()?,
            kind,
            m::ArtifactFormatVersion::new(v.format_version)?,
            v.partition.as_ref().map(TryInto::try_into).transpose()?,
            v.sha256
                .as_slice()
                .try_into()
                .map_err(|_| MappingError::Invalid("sha256"))?,
            v.size_bytes,
            m::StorageLocation::new(
                location.backend.clone(),
                m::StorageKey::new(location.key.clone())?,
            )?,
            v.resident_bytes,
        )?)
    }
}
impl From<&m::ArtifactReference> for p::ArtifactReference {
    fn from(v: &m::ArtifactReference) -> Self {
        Self {
            artifact_id: v.id().as_uuid().as_bytes().to_vec(),
            content: Some(v.content().into()),
            kind: match v.kind() {
                m::ArtifactKind::Shard => p::ArtifactKind::Shard,
                m::ArtifactKind::Dependencies => p::ArtifactKind::Dependencies,
                m::ArtifactKind::BuildManifest => p::ArtifactKind::BuildManifest,
                m::ArtifactKind::Credentials => p::ArtifactKind::Credentials,
            } as i32,
            format_version: v.format().get(),
            partition: v.partition().map(Into::into),
            sha256: v.sha256().to_vec(),
            size_bytes: v.size_bytes(),
            location: Some(p::StorageLocation {
                backend: v.location().backend().into(),
                key: v.location().key().as_str().into(),
            }),
            resident_bytes: v.resident_bytes(),
        }
    }
}
impl TryFrom<&p::BuildPin> for m::BuildPin {
    type Error = MappingError;
    fn try_from(v: &p::BuildPin) -> Result<Self, Self::Error> {
        Ok(Self {
            repository_id: m::RepositoryId::new(v.repository_id)?,
            build: required(&v.build, "build")?.try_into()?,
        })
    }
}
impl From<&m::BuildPin> for p::BuildPin {
    fn from(v: &m::BuildPin) -> Self {
        Self {
            repository_id: v.repository_id.get(),
            build: Some((&v.build).into()),
        }
    }
}
/// The number of builds a request's pins name.
pub(crate) fn pin_count(v: Option<&p::BuildPins>) -> usize {
    v.map_or(0, |v| v.repository_ids.len())
}
/// A request's build pins in wire order; absent pins are none.
pub(crate) fn build_pins(v: Option<&p::BuildPins>) -> Result<Vec<m::BuildPin>, MappingError> {
    let Some(v) = v else {
        return Ok(vec![]);
    };
    let n = v.repository_ids.len();
    if v.attempts.len() != n || v.build_ids.len() != n * 16 {
        return Err(MappingError::Invalid("build pins"));
    }
    v.repository_ids
        .iter()
        .zip(v.build_ids.as_chunks::<16>().0)
        .zip(&v.attempts)
        .map(|((&repository, build), &attempt)| {
            Ok(m::BuildPin {
                repository_id: m::RepositoryId::new(repository)?,
                build: m::BuildAttemptIdentity {
                    build_id: m::uuid_from_bytes(build)?.try_into()?,
                    attempt: m::BuildAttemptNumber::new(attempt)?,
                },
            })
        })
        .collect()
}
impl From<&[m::BuildPin]> for p::BuildPins {
    fn from(v: &[m::BuildPin]) -> Self {
        Self {
            repository_ids: v.iter().map(|b| b.repository_id.get()).collect(),
            build_ids: v
                .iter()
                .flat_map(|b| *b.build.build_id.as_uuid().as_bytes())
                .collect::<Vec<_>>()
                .into(),
            attempts: v.iter().map(|b| b.build.attempt.get()).collect(),
        }
    }
}
impl TryFrom<&p::FilePosition> for m::FilePosition {
    type Error = MappingError;
    fn try_from(v: &p::FilePosition) -> Result<Self, Self::Error> {
        Ok(Self {
            repository_id: m::RepositoryId::new(v.repository_id)?,
            partition: v.partition,
            file_ordinal: v.file_ordinal,
        })
    }
}
impl From<&m::FilePosition> for p::FilePosition {
    fn from(v: &m::FilePosition) -> Self {
        Self {
            repository_id: v.repository_id.get(),
            partition: v.partition,
            file_ordinal: v.file_ordinal,
        }
    }
}
impl TryFrom<&p::ReadScope> for m::ReadScope {
    type Error = MappingError;
    fn try_from(v: &p::ReadScope) -> Result<Self, Self::Error> {
        if v.repository_ids.len() > 10_000 {
            return Err(MappingError::Invalid("scope size"));
        }
        let repos = v
            .repository_ids
            .iter()
            .map(|id| m::RepositoryId::new(*id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self::new(
            m::uuid_from_bytes(&v.tenant_id)?.try_into()?,
            repos,
        ))
    }
}
impl TryFrom<&p::ByteRange> for m::ByteRange {
    type Error = MappingError;
    fn try_from(v: &p::ByteRange) -> Result<Self, Self::Error> {
        Ok(Self::new(v.start, v.end)?)
    }
}
impl TryFrom<&p::BuildManifest> for m::BuildManifest {
    type Error = MappingError;
    fn try_from(v: &p::BuildManifest) -> Result<Self, Self::Error> {
        fn state(v: i32) -> Result<m::DatasetStatus, MappingError> {
            match p::DatasetStatus::try_from(v) {
                Ok(p::DatasetStatus::Disabled) => Ok(m::DatasetStatus::Disabled),
                Ok(p::DatasetStatus::Complete) => Ok(m::DatasetStatus::Complete),
                Ok(p::DatasetStatus::Empty) => Ok(m::DatasetStatus::Empty),
                _ => Err(MappingError::Invalid("dataset status")),
            }
        }
        let artifacts = v
            .artifacts
            .iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()?;
        let diagnostic_counts = v
            .diagnostic_counts
            .iter()
            .map(|c| m::DiagnosticCount {
                code: c.code.clone(),
                count: c.count,
            })
            .collect();
        let committed_at = required(&v.committed_at, "committed_at")?;
        if committed_at.nanos != 0 {
            return Err(MappingError::Invalid("committed_at"));
        }
        Ok(Self::new(
            required(&v.content, "content")?.try_into()?,
            committed_at.seconds,
            artifacts,
            state(v.dependencies)?,
            state(v.credentials)?,
            diagnostic_counts,
            v.output_revision,
        )?)
    }
}

pub fn query_from_wire(ast: &p::SearchAst) -> Result<q::PreparedQuery, MappingError> {
    use p::search_ast::Node;
    let mut stack = vec![(ast, 1)];
    let mut nodes = 0;
    while let Some((node, depth)) = stack.pop() {
        nodes += 1;
        if depth > q::MAX_AST_DEPTH {
            return Err(q::ValidateError::TooDeep.into());
        }
        if nodes > q::MAX_AST_NODES {
            return Err(q::ValidateError::TooManyNodes.into());
        }
        match node
            .node
            .as_ref()
            .ok_or(MappingError::Invalid("AST node"))?
        {
            Node::AndNode(n) | Node::OrNode(n) => {
                if nodes + stack.len() + n.children.len() > q::MAX_AST_NODES {
                    return Err(q::ValidateError::TooManyNodes.into());
                }
                stack.extend(n.children.iter().map(|c| (c, depth + 1)));
            }
            Node::NotNode(n) => stack.push((required(&n.inner, "NOT inner")?.as_ref(), depth + 1)),
            _ => {}
        }
    }
    Ok(q::PreparedQuery::new(convert(ast)?)?)
}
fn field(v: Option<i32>) -> Result<Option<q::Field>, MappingError> {
    let Some(v) = v else {
        return Ok(None);
    };
    Ok(Some(match p::QueryField::try_from(v) {
        Ok(p::QueryField::Content) => q::Field::Content,
        Ok(p::QueryField::Path) => q::Field::Path,
        Ok(p::QueryField::Filename) => q::Field::Filename,
        Ok(p::QueryField::Extension) => q::Field::Extension,
        Ok(p::QueryField::SymbolName) => q::Field::SymbolName,
        Ok(p::QueryField::Language) => q::Field::Language,
        _ => return Err(MappingError::Invalid("query field")),
    }))
}
fn bounded_clone(s: &str, pattern: bool) -> Result<String, MappingError> {
    if s.len()
        > if pattern {
            q::MAX_PATTERN_BYTES
        } else {
            q::MAX_TEXT_BYTES
        }
    {
        return Err(q::ValidateError::TooLong.into());
    }
    Ok(s.into())
}
pub(crate) fn symbol_kind(v: i32) -> Result<q::SymbolKind, MappingError> {
    let value = p::SymbolKind::try_from(v).map_err(|_| MappingError::Invalid("symbol kind"))?;
    q::SymbolKind::from_token(
        value
            .as_str_name()
            .strip_prefix("SYMBOL_KIND_")
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
    )
    .ok_or(MappingError::Invalid("symbol kind"))
}
fn symbol_name(n: &p::SymbolNameMatcher) -> Result<q::SymbolNameMatcher, MappingError> {
    Ok(
        match n
            .matcher
            .as_ref()
            .ok_or(MappingError::Invalid("symbol matcher"))?
        {
            p::symbol_name_matcher::Matcher::Contains(m) => q::SymbolNameMatcher::Contains {
                text: bounded_clone(&m.text, false)?,
                case_mode: case_mode(m.case_mode)?,
            },
            p::symbol_name_matcher::Matcher::ExactMatch(m) => q::SymbolNameMatcher::Equals {
                text: bounded_clone(&m.text, false)?,
                case_mode: case_mode(m.case_mode)?,
            },
            p::symbol_name_matcher::Matcher::Regex(m) => q::SymbolNameMatcher::Regex {
                pattern: bounded_clone(&m.text, true)?,
                case_mode: case_mode(m.case_mode)?,
            },
            p::symbol_name_matcher::Matcher::Words(m) => {
                if m.words.is_empty() || m.words.len() > q::MAX_NAME_WORDS {
                    return Err(q::ValidateError::TooManyWords.into());
                }
                q::SymbolNameMatcher::Words {
                    words: m
                        .words
                        .iter()
                        .map(|w| bounded_clone(w, false))
                        .collect::<Result<_, _>>()?,
                    phrase: m.phrase,
                }
            }
        },
    )
}
/// Defined kinds, each listed once.
fn symbol_kinds(kinds: &[i32]) -> Result<q::SymbolKinds, MappingError> {
    let set: q::SymbolKinds = kinds
        .iter()
        .map(|k| symbol_kind(*k))
        .collect::<Result<_, _>>()?;
    if set.iter().count() != kinds.len() {
        return Err(MappingError::Invalid("symbol kinds"));
    }
    Ok(set)
}
fn convert(ast: &p::SearchAst) -> Result<q::SearchAst, MappingError> {
    use p::search_ast::Node;
    Ok(
        match ast.node.as_ref().ok_or(MappingError::Invalid("AST node"))? {
            Node::MatchAll(_) => q::SearchAst::MatchAll,
            Node::AndNode(n) => {
                q::SearchAst::And(n.children.iter().map(convert).collect::<Result<_, _>>()?)
            }
            Node::OrNode(n) => {
                q::SearchAst::Or(n.children.iter().map(convert).collect::<Result<_, _>>()?)
            }
            Node::NotNode(n) => {
                q::SearchAst::Not(Box::new(convert(required(&n.inner, "NOT inner")?)?))
            }
            Node::Literal(n) => q::SearchAst::Literal {
                text: bounded_clone(&n.text, false)?,
                field: field(n.field)?,
                case_mode: case_mode(n.case_mode)?,
            },
            Node::Text(n) => {
                if n.text.len() > q::MAX_TEXT_NODE_BYTES {
                    return Err(q::ValidateError::TooLong.into());
                }
                q::SearchAst::Text {
                    text: n.text.clone(),
                }
            }
            Node::Regex(n) => q::SearchAst::Regex {
                pattern: bounded_clone(&n.pattern, true)?,
                field: field(n.field)?,
                case_mode: case_mode(n.case_mode)?,
            },
            Node::Filter(n) => q::SearchAst::Filter(
                match n
                    .kind
                    .as_ref()
                    .ok_or(MappingError::Invalid("filter kind"))?
                {
                    p::filter_node::Kind::PathContains(s) => {
                        q::FilterAst::PathContains(bounded_clone(s, false)?)
                    }
                    p::filter_node::Kind::PathGlob(s) => {
                        q::FilterAst::PathGlob(bounded_clone(s, true)?)
                    }
                    p::filter_node::Kind::PathRegex(s) => {
                        q::FilterAst::PathRegex(bounded_clone(s, true)?)
                    }
                    p::filter_node::Kind::Language(s) => {
                        q::FilterAst::Language(bounded_clone(s, false)?)
                    }
                    p::filter_node::Kind::SymbolKind(k) => {
                        q::FilterAst::SymbolKind(symbol_kind(*k)?)
                    }
                    p::filter_node::Kind::SymbolName(n) => {
                        q::FilterAst::SymbolName(symbol_name(n)?)
                    }
                    p::filter_node::Kind::Symbol(n) => q::FilterAst::Symbol {
                        name: symbol_name(required(&n.name, "symbol name")?)?,
                        kinds: symbol_kinds(&n.excluded_kinds)?.iter().fold(
                            if n.kinds.is_empty() {
                                q::SymbolKinds::ALL
                            } else {
                                symbol_kinds(&n.kinds)?
                            },
                            q::SymbolKinds::without,
                        ),
                    },
                },
            ),
        },
    )
}

/// The wire form of a prepared query: its normalised tree, not the tree as sent. What the
/// analysis takes from the tree as sent, such as the order of the module text and repeated
/// words, is not preserved when the result is prepared again.
pub fn query_to_wire(query: &q::PreparedQuery) -> p::SearchAst {
    to_wire(query.ast())
}
fn wire_field(f: Option<q::Field>) -> Option<i32> {
    f.map(|f| match f {
        q::Field::Content => p::QueryField::Content,
        q::Field::Path => p::QueryField::Path,
        q::Field::Filename => p::QueryField::Filename,
        q::Field::Extension => p::QueryField::Extension,
        q::Field::SymbolName => p::QueryField::SymbolName,
        q::Field::Language => p::QueryField::Language,
    } as i32)
}
fn to_wire(ast: &q::SearchAst) -> p::SearchAst {
    use p::search_ast::Node;
    let children = |c: &[q::SearchAst]| c.iter().map(to_wire).collect();
    let node = match ast {
        q::SearchAst::MatchAll => Node::MatchAll(p::MatchAllNode {}),
        q::SearchAst::And(c) => Node::AndNode(p::BooleanNode {
            children: children(c),
        }),
        q::SearchAst::Or(c) => Node::OrNode(p::BooleanNode {
            children: children(c),
        }),
        q::SearchAst::Not(c) => Node::NotNode(Box::new(p::NotNode {
            inner: Some(Box::new(to_wire(c))),
        })),
        q::SearchAst::Text { text } => Node::Text(p::TextNode { text: text.clone() }),
        q::SearchAst::Literal {
            text,
            field,
            case_mode,
        } => Node::Literal(p::LiteralNode {
            text: text.clone(),
            field: wire_field(*field),
            case_mode: wire_case(*case_mode),
        }),
        q::SearchAst::Regex {
            pattern,
            field,
            case_mode,
        } => Node::Regex(p::RegexNode {
            pattern: pattern.clone(),
            field: wire_field(*field),
            case_mode: wire_case(*case_mode),
        }),
        q::SearchAst::Filter(f) => Node::Filter(p::FilterNode {
            kind: Some(match f {
                q::FilterAst::PathContains(s) => p::filter_node::Kind::PathContains(s.clone()),
                q::FilterAst::PathGlob(s) => p::filter_node::Kind::PathGlob(s.clone()),
                q::FilterAst::PathRegex(s) => p::filter_node::Kind::PathRegex(s.clone()),
                q::FilterAst::Language(s) => p::filter_node::Kind::Language(s.clone()),
                q::FilterAst::SymbolKind(k) => {
                    p::filter_node::Kind::SymbolKind(wire_symbol_kind(*k))
                }
                q::FilterAst::SymbolName(m) => {
                    p::filter_node::Kind::SymbolName(wire_symbol_name(m))
                }
                q::FilterAst::Symbol { name, kinds } => {
                    p::filter_node::Kind::Symbol(p::SymbolFilter {
                        name: Some(wire_symbol_name(name)),
                        kinds: vec![],
                        excluded_kinds: q::SymbolKind::ALL
                            .into_iter()
                            .filter(|k| !kinds.contains(*k))
                            .map(wire_symbol_kind)
                            .collect(),
                    })
                }
            }),
        }),
    };
    p::SearchAst { node: Some(node) }
}

fn wire_symbol_name(m: &q::SymbolNameMatcher) -> p::SymbolNameMatcher {
    p::SymbolNameMatcher {
        matcher: Some(match m {
            q::SymbolNameMatcher::Contains { text, case_mode } => {
                p::symbol_name_matcher::Matcher::Contains(p::TextMatcher {
                    text: text.clone(),
                    case_mode: wire_case(*case_mode),
                })
            }
            q::SymbolNameMatcher::Equals { text, case_mode } => {
                p::symbol_name_matcher::Matcher::ExactMatch(p::TextMatcher {
                    text: text.clone(),
                    case_mode: wire_case(*case_mode),
                })
            }
            q::SymbolNameMatcher::Regex { pattern, case_mode } => {
                p::symbol_name_matcher::Matcher::Regex(p::TextMatcher {
                    text: pattern.clone(),
                    case_mode: wire_case(*case_mode),
                })
            }
            q::SymbolNameMatcher::Words { words, phrase } => {
                p::symbol_name_matcher::Matcher::Words(p::NameWords {
                    words: words.clone(),
                    phrase: *phrase,
                })
            }
        }),
    }
}
fn wire_symbol_kind(k: q::SymbolKind) -> i32 {
    p::SymbolKind::from_str_name(&format!(
        "SYMBOL_KIND_{}",
        k.as_token().to_ascii_uppercase()
    ))
    .expect("domain symbol kind") as i32
}

impl TryFrom<&p::Lease> for m::BuildLease {
    type Error = MappingError;
    fn try_from(v: &p::Lease) -> Result<Self, Self::Error> {
        let expiry = required(&v.expires_at, "lease expiry")?;
        Ok(Self {
            expires_at: m::LeaseExpiry::new(expiry.seconds, expiry.nanos)?,
        })
    }
}
impl TryFrom<&p::AttemptAuthority> for m::AttemptAuthority {
    type Error = MappingError;
    fn try_from(v: &p::AttemptAuthority) -> Result<Self, Self::Error> {
        Ok(Self {
            node: required(&v.node, "node")?.try_into()?,
            build: required(&v.build, "build")?.try_into()?,
        })
    }
}
impl TryFrom<&p::CompleteBuildRequest> for m::BuildCompletion {
    type Error = MappingError;
    fn try_from(v: &p::CompleteBuildRequest) -> Result<Self, Self::Error> {
        let authority = required(&v.authority, "authority")?.try_into()?;
        let outcome = match v
            .outcome
            .as_ref()
            .ok_or(MappingError::Invalid("completion outcome"))?
        {
            p::complete_build_request::Outcome::Manifest(a) => {
                m::BuildOutcome::Success(a.try_into()?)
            }
            p::complete_build_request::Outcome::Failure(f) => {
                m::BuildOutcome::Failure(m::BuildFailure {
                    kind: match p::BuildFailureKind::try_from(f.kind) {
                        Ok(p::BuildFailureKind::Fetch) => m::BuildFailureKind::Fetch,
                        Ok(p::BuildFailureKind::Extraction) => m::BuildFailureKind::Extraction,
                        Ok(p::BuildFailureKind::Storage) => m::BuildFailureKind::Storage,
                        Ok(p::BuildFailureKind::Cancelled) => m::BuildFailureKind::Cancelled,
                        Ok(p::BuildFailureKind::ResourceLimit) => {
                            m::BuildFailureKind::ResourceLimit
                        }
                        Ok(p::BuildFailureKind::Internal) => m::BuildFailureKind::Internal,
                        _ => return Err(MappingError::Invalid("build failure kind")),
                    },
                    diagnostics: f
                        .diagnostics
                        .iter()
                        .map(|d| {
                            Ok(m::Diagnostic {
                                code: d.code.clone(),
                                message: d.message.clone(),
                                path: d
                                    .path
                                    .as_ref()
                                    .map(|s| m::RepositoryPath::new(s.clone()))
                                    .transpose()?,
                            })
                        })
                        .collect::<Result<_, MappingError>>()?,
                })
            }
        };
        Ok(Self::new(
            authority,
            m::uuid_from_bytes(&v.completion_id)?.try_into()?,
            outcome,
        )?)
    }
}

fn case_mode(v: i32) -> Result<q::CaseMode, MappingError> {
    match p::CaseMode::try_from(v) {
        Ok(p::CaseMode::Auto) => Ok(q::CaseMode::Auto),
        Ok(p::CaseMode::Yes) => Ok(q::CaseMode::Yes),
        Ok(p::CaseMode::No) => Ok(q::CaseMode::No),
        _ => Err(MappingError::Invalid("case mode")),
    }
}
fn wire_case(v: q::CaseMode) -> i32 {
    (match v {
        q::CaseMode::Auto => p::CaseMode::Auto,
        q::CaseMode::Yes => p::CaseMode::Yes,
        q::CaseMode::No => p::CaseMode::No,
    }) as i32
}
