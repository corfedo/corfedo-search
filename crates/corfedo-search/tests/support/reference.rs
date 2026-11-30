//! Reference evaluator of `Search` and `Tally`: the truth of a prepared query's tree for a file,
//! the evidence and statistics of its ranking terms, scores, relevance, order keys, the full
//! result order, the ranges of a hit and tallies, computed by direct scans of the files, paths
//! and declarations of shard readers and from a given module ranking. It reads no postings and no
//! superindex, runs no planner and computes every score from its definition. Content phrases and regexes match
//! the content bytes; other phrases, regexes and filters are evaluated by the substring oracle.
#![allow(dead_code)]

#[path = "../../../../tests/support/substring_oracle.rs"]
pub mod substring_oracle;

use corfedo_discovery::ModuleKey;
use corfedo_model::{FilePosition, RepositoryId};
use corfedo_query::analysis::{Term, TermKind, TermRole, TraitPreference};
use corfedo_query::{
    CaseMode, Field, FilterAst, PreparedQuery, SearchAst, SymbolKind, token_start,
};
use corfedo_scoring::FileTraits;
use corfedo_search::ResultType;
use corfedo_shard::ShardReader;
use std::collections::BTreeMap;
use substring_oracle::OracleFile;

/// Modules of the module ranking that give a file a module rank.
pub const MODULE_DEPTH: usize = 100;
/// The projection byte of file results.
pub const FILE_MATCH: u8 = 1;
/// The projection byte of file-name results.
pub const FILE_NAME: u8 = 2;
/// The projection byte of repository results.
pub const REPOSITORY: u8 = 3;
/// Projection byte, inverted relevance, module rank and file position.
pub const KEY_LEN: usize = 1 + 8 + 4 + 8 + 4 + 4;

/// The value of a query node for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown,
}

impl Truth {
    fn of(value: bool) -> Self {
        if value { Self::True } else { Self::False }
    }

    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }
}

/// A file of a shard as the reference reads it.
#[derive(Debug, Clone)]
pub struct File<'a> {
    pub position: FilePosition,
    pub path: &'a str,
    pub language: &'a str,
    /// The content search reads: empty for a stored file.
    pub content: &'a [u8],
    /// The length of the stored content, compared with `max_file_bytes`.
    pub content_len: usize,
    pub traits: FileTraits,
    /// The names and kinds of the file's declarations that declare a name.
    pub declarations: Vec<(&'a str, SymbolKind)>,
}

impl<'a> File<'a> {
    pub fn new(reader: &'a ShardReader, ordinal: u32) -> Self {
        let view = reader.file(ordinal);
        let declarations = view
            .symbols()
            .map(|s| reader.symbol(s))
            .filter_map(|s| {
                corfedo_search::content::canonical_kind(s.kind()).map(|k| (s.name(), k))
            })
            .collect();
        Self {
            position: FilePosition {
                repository_id: reader.header().content.repository_id,
                partition: partition(reader),
                file_ordinal: ordinal,
            },
            path: view.path(),
            language: view.language(),
            content: view.searchable_content(),
            content_len: view.content_len() as usize,
            traits: view.traits(),
            declarations,
        }
    }

    /// The file name before its first `.`.
    pub fn name(&self) -> &'a str {
        let name = self.path.rsplit('/').next().expect("file name");
        name.split('.').next().expect("stem")
    }

    /// The directory the file is directly in; `.` for the repository root.
    pub fn directory(&self) -> &'a str {
        self.path.rsplit_once('/').map_or(".", |(d, _)| d)
    }

    /// The file for the substring oracle, which evaluates no content leaf: its content is empty.
    fn oracle(&self) -> OracleFile {
        OracleFile {
            path: self.path.to_owned(),
            content: String::new(),
            language: self.language.to_owned(),
            symbols: self
                .declarations
                .iter()
                .map(|(name, kind)| ((*name).to_owned(), *kind))
                .collect(),
        }
    }
}

/// The files of `reader` in ordinal order.
pub fn files(reader: &ShardReader) -> Vec<File<'_>> {
    (0..reader.file_count())
        .map(|ordinal| File::new(reader, ordinal))
        .collect()
}

fn partition(reader: &ShardReader) -> u32 {
    reader.header().partition.expect("partition").ordinal()
}

/// The truth of `query`'s tree for `file`: text nodes by their terms' evidence, content phrases
/// and regexes by [`content_matches`] (unknown for stored content longer than `max_file_bytes`),
/// other leaves by the substring oracle, and `AND`, `OR` and `NOT` three-valued.
pub fn truth(query: &PreparedQuery, file: &File<'_>, max_file_bytes: usize) -> Truth {
    let oracle = file.oracle();
    node(query, query.ast(), file, &oracle, max_file_bytes)
}

fn node(
    query: &PreparedQuery,
    ast: &SearchAst,
    file: &File<'_>,
    oracle: &OracleFile,
    max_file_bytes: usize,
) -> Truth {
    let children = |c: &[SearchAst]| -> Vec<Truth> {
        c.iter()
            .map(|n| node(query, n, file, oracle, max_file_bytes))
            .collect()
    };
    match ast {
        SearchAst::MatchAll => Truth::True,
        SearchAst::And(c) => {
            let values = children(c);
            if values.contains(&Truth::False) {
                Truth::False
            } else if values.contains(&Truth::Unknown) {
                Truth::Unknown
            } else {
                Truth::True
            }
        }
        SearchAst::Or(c) => {
            let values = children(c);
            if values.contains(&Truth::True) {
                Truth::True
            } else if values.contains(&Truth::Unknown) {
                Truth::Unknown
            } else {
                Truth::False
            }
        }
        SearchAst::Not(c) => node(query, c, file, oracle, max_file_bytes).not(),
        SearchAst::Text { text } => {
            let terms = query.text_terms(text);
            assert!(!terms.is_empty(), "a text node of the tree has terms");
            Truth::of(terms.iter().any(|t| evidence(t, file).any()))
        }
        SearchAst::Literal {
            field: None | Some(Field::Content),
            ..
        }
        | SearchAst::Regex {
            field: None | Some(Field::Content),
            ..
        } => {
            if file.content_len > max_file_bytes {
                return Truth::Unknown;
            }
            Truth::of(content_matches(ast, file.content))
        }
        leaf => Truth::of(substring_oracle::evaluate(leaf, oracle).matched),
    }
}

/// Whether a content phrase or regex matches `content`, a byte string that need not be UTF-8.
/// A phrase is a contiguous byte string, compared exactly when its case mode is sensitive (`Auto`
/// with an ASCII uppercase letter) and with ASCII letters folded otherwise; non-ASCII bytes stay
/// exact. A regex is a byte regex, multi-line, with Unicode on, case-insensitive unless its case
/// mode is sensitive (`Auto` with an uppercase literal or class); any match counts, an empty
/// one too.
pub fn content_matches(leaf: &SearchAst, content: &[u8]) -> bool {
    match leaf {
        SearchAst::Literal {
            text, case_mode, ..
        } => {
            let case = match case_mode {
                CaseMode::Yes => true,
                CaseMode::No => false,
                CaseMode::Auto => text.bytes().any(|b| b.is_ascii_uppercase()),
            };
            let needle = text.as_bytes();
            assert!(!needle.is_empty(), "a phrase has bytes");
            content.windows(needle.len()).any(|window| {
                if case {
                    window == needle
                } else {
                    window.eq_ignore_ascii_case(needle)
                }
            })
        }
        SearchAst::Regex {
            pattern, case_mode, ..
        } => {
            let case = match case_mode {
                CaseMode::Yes => true,
                CaseMode::No => false,
                CaseMode::Auto => substring_oracle::regex_uppercase(pattern),
            };
            regex::bytes::RegexBuilder::new(pattern)
                .case_insensitive(!case)
                .multi_line(true)
                .build()
                .expect("a valid regex")
                .is_match(content)
        }
        _ => panic!("a content phrase or regex"),
    }
}

/// The evidence of one term in one file.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Evidence {
    /// Token starts of the content where a content form begins.
    pub count: u32,
    /// A declared name has a content form at a token start.
    pub declared: bool,
    /// The greatest kind factor of the declarations whose name equals a symbol term's text.
    pub definition: f64,
    /// The path has a path form at a token start.
    pub path: bool,
    /// The file name before its first `.` has a path form at a token start.
    pub file: bool,
}

impl Evidence {
    /// Whether the term has evidence in the file, as a text node's truth reads it.
    pub fn any(&self) -> bool {
        self.count > 0 || self.declared || self.path || self.file
    }

    /// `count / (count + 2) + 1.5 · declared + definition + path + file`, added left to right.
    pub fn value(&self) -> f64 {
        let flag = |b: bool| if b { 1.0 } else { 0.0 };
        let count = f64::from(self.count);
        count / (count + 2.0)
            + 1.5 * flag(self.declared)
            + self.definition
            + flag(self.path)
            + flag(self.file)
    }
}

/// Whether content and declared names compare `term`'s forms as written: a symbol with an ASCII
/// uppercase letter. Every other term, and every term in paths and file names, compares ASCII
/// case-insensitively.
pub fn case_sensitive(term: &Term) -> bool {
    term.kind == TermKind::Symbol && term.text.bytes().any(|b| b.is_ascii_uppercase())
}

/// The evidence of `term` in `file`, by scanning its content, declared names, path and file name.
pub fn evidence(term: &Term, file: &File<'_>) -> Evidence {
    let case = case_sensitive(term);
    let content_forms = term.content_forms();
    let path_forms = term.path_forms();
    let definition = if term.kind == TermKind::Symbol {
        file.declarations
            .iter()
            .filter(|(name, _)| {
                if case {
                    *name == term.text
                } else {
                    name.eq_ignore_ascii_case(&term.text)
                }
            })
            .map(|(_, kind)| kind_factor(*kind))
            .fold(0.0, f64::max)
    } else {
        0.0
    };
    Evidence {
        count: starts(file.content, &content_forms, case) as u32,
        declared: file
            .declarations
            .iter()
            .any(|(name, _)| starts(name.as_bytes(), &content_forms, case) > 0),
        definition,
        path: starts(file.path.as_bytes(), &path_forms, false) > 0,
        file: starts(file.name().as_bytes(), &path_forms, false) > 0,
    }
}

/// The token starts of `text` where one of `forms` begins, each position once; `case` compares
/// bytes exactly, else ASCII case-insensitively.
pub fn starts(text: &[u8], forms: &[String], case: bool) -> usize {
    (0..text.len())
        .filter(|&i| {
            token_start(text, i)
                && forms.iter().any(|form| {
                    let form = form.as_bytes();
                    text.get(i..i + form.len()).is_some_and(|window| {
                        if case {
                            window == form
                        } else {
                            window.eq_ignore_ascii_case(form)
                        }
                    })
                })
        })
        .count()
}

/// The kind factor of a declaration.
pub fn kind_factor(kind: SymbolKind) -> f64 {
    use SymbolKind::*;
    match kind {
        Class => 3.0,
        Interface | Struct | Trait | Type => 2.5,
        Function | Method | Constructor | Enum => 2.0,
        Constant | Module | Macro => 1.5,
        Variable | Property | Resource => 1.0,
    }
}

/// The trait factor of a file under the query's preference: test and generated files score half
/// unless the query prefers them, vendor and binary files a fifth; factors multiply.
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

/// The module factor of a module rank: `1 + 0.5 / (1 + rank / 3)` below [`MODULE_DEPTH`], and 1
/// for a rank at or above it or none.
pub fn module_factor(rank: Option<u32>) -> f64 {
    match rank {
        Some(rank) if (rank as usize) < MODULE_DEPTH => 1.0 + 0.5 / (1.0 + f64::from(rank) / 3.0),
        _ => 1.0,
    }
}

/// The weight of a term: 1 for topic terms, 0.2 for request terms.
pub fn weight(term: &Term) -> f64 {
    match term.role {
        TermRole::Topic => 1.0,
        TermRole::Request => 0.2,
    }
}

/// The term statistics of one repository's build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statistics {
    /// `N`: the files of the build over all its shards.
    pub files: u64,
    /// `df` per term: the files with a content count above zero or path evidence.
    pub df: Vec<u64>,
}

/// The statistics of `terms` over `shards`, every shard of one repository's build.
pub fn statistics(terms: &[Term], shards: &[&ShardReader]) -> Statistics {
    check_build(shards);
    let mut stats = Statistics {
        files: 0,
        df: vec![0; terms.len()],
    };
    for reader in shards {
        for file in files(reader) {
            stats.files += 1;
            for (df, term) in stats.df.iter_mut().zip(terms) {
                let e = evidence(term, &file);
                if e.count > 0 || e.path {
                    *df += 1;
                }
            }
        }
    }
    stats
}

/// Asserts that `shards` are every partition of one build, each once.
fn check_build(shards: &[&ShardReader]) {
    let first = shards.first().expect("a build has shards").header();
    let count = first.partition.expect("partition").count();
    let mut ordinals: Vec<u32> = shards
        .iter()
        .map(|r| {
            let header = r.header();
            assert_eq!(header.content, first.content, "one build");
            assert_eq!(
                header.partition.expect("partition").count(),
                count,
                "one build"
            );
            partition(r)
        })
        .collect();
    ordinals.sort_unstable();
    assert_eq!(
        ordinals,
        (0..count).collect::<Vec<_>>(),
        "every partition once"
    );
}

/// The idf ratio of each term: `ln(1 + N / (1 + df))` divided by its mean over the terms, the
/// mean being the sum in term order divided by the number of terms; 1 when the mean is 0.
pub fn idf(stats: &Statistics) -> Vec<f64> {
    let raw: Vec<f64> = stats
        .df
        .iter()
        .map(|df| (1.0 + stats.files as f64 / (1.0 + *df as f64)).ln())
        .collect();
    let mut total = 0.0;
    for value in &raw {
        total += value;
    }
    let mean = total / raw.len() as f64;
    raw.into_iter()
        .map(|value| if mean == 0.0 { 1.0 } else { value / mean })
        .collect()
}

/// The factor of each term: `w_t × (idf_t / mean)`.
pub fn factors(terms: &[Term], stats: &Statistics) -> Vec<f64> {
    terms
        .iter()
        .zip(idf(stats))
        .map(|(term, ratio)| weight(term) * ratio)
        .collect()
}

/// `prior × module × sum`, the sum adding factor × [`Evidence::value`] over the terms in their
/// order from 0, or 1 without terms.
pub fn score(factors: &[f64], evidence: &[Evidence], prior: f64, module_rank: Option<u32>) -> f64 {
    assert_eq!(factors.len(), evidence.len(), "evidence per term");
    let sum = if factors.is_empty() {
        1.0
    } else {
        let mut sum = 0.0;
        for (factor, e) in factors.iter().zip(evidence) {
            sum += factor * e.value();
        }
        sum
    };
    prior * module_factor(module_rank) * sum
}

/// `round(score × 1,000,000)`.
pub fn relevance(score: f64) -> i64 {
    (score * 1_000_000.0).round() as i64
}

/// The order key of a file: projection byte, `i64::MAX − relevance`, module rank
/// ([`MODULE_DEPTH`] for none) and position, big-endian.
pub fn order_key(
    projection: u8,
    relevance: i64,
    module_rank: u32,
    position: &FilePosition,
) -> Vec<u8> {
    let mut key = Vec::with_capacity(KEY_LEN);
    key.push(projection);
    key.extend(((i64::MAX - relevance) as u64).to_be_bytes());
    key.extend(module_rank.to_be_bytes());
    key.extend(position.repository_id.get().to_be_bytes());
    key.extend(position.partition.to_be_bytes());
    key.extend(position.file_ordinal.to_be_bytes());
    key
}

/// The module rank of `file` in `modules`: the place of the module it is directly in among the
/// first [`MODULE_DEPTH`].
pub fn module_rank(modules: &[ModuleKey], file: &File<'_>) -> Option<u32> {
    modules
        .iter()
        .take(MODULE_DEPTH)
        .position(|m| {
            m.repository_id == file.position.repository_id && m.directory == file.directory()
        })
        .map(|rank| rank as u32)
}

/// A search request as the reference takes it.
#[derive(Clone)]
pub struct Request<'a> {
    pub query: &'a PreparedQuery,
    /// Every shard of the build of each repository of the scope.
    pub shards: Vec<&'a ShardReader>,
    pub result_type: ResultType,
    pub max_file_bytes: usize,
    /// The module ranking of the request's repositories, rank 0 first. It applies only to
    /// queries with a module text.
    pub modules: Vec<ModuleKey>,
}

/// A file result with its place in the order.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub key: Vec<u8>,
    pub position: FilePosition,
    pub score: f64,
    pub relevance: i64,
    /// [`MODULE_DEPTH`] without a module rank.
    pub module_rank: u32,
}

/// A repository result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryHit {
    pub repository: RepositoryId,
    /// The projection byte and the repository id, big-endian.
    pub key: Vec<u8>,
}

/// The order key of a repository result.
pub fn repository_key(repository: RepositoryId) -> Vec<u8> {
    let mut key = vec![REPOSITORY];
    key.extend(repository.get().to_be_bytes());
    key
}

/// The full result of a request.
#[derive(Debug, Clone, PartialEq)]
pub enum Results {
    /// File or file-name results in key order.
    Files(Vec<Hit>),
    /// The repositories with a hit, in repository order.
    Repositories(Vec<RepositoryHit>),
}

impl Results {
    pub fn hits(&self) -> &[Hit] {
        match self {
            Self::Files(hits) => hits,
            Self::Repositories(_) => panic!("file results"),
        }
    }

    pub fn repositories(&self) -> &[RepositoryHit] {
        match self {
            Self::Repositories(repositories) => repositories,
            Self::Files(_) => panic!("repository results"),
        }
    }
}

/// The shards of each repository, in repository order.
pub fn by_repository<'a>(
    shards: &[&'a ShardReader],
) -> BTreeMap<RepositoryId, Vec<&'a ShardReader>> {
    let mut out: BTreeMap<RepositoryId, Vec<&'a ShardReader>> = BTreeMap::new();
    for reader in shards {
        out.entry(reader.header().content.repository_id)
            .or_default()
            .push(reader);
    }
    for shards in out.values_mut() {
        shards.sort_by_key(|r| partition(r));
        check_build(shards);
    }
    out
}

/// Every result of `request` in its order.
pub fn search(request: &Request<'_>) -> Results {
    let query = request.query;
    let repositories = by_repository(&request.shards);
    if request.result_type == ResultType::Repository {
        return Results::Repositories(
            repositories
                .into_iter()
                .filter(|(_, shards)| {
                    shards.iter().any(|reader| {
                        files(reader)
                            .iter()
                            .any(|f| truth(query, f, request.max_file_bytes) == Truth::True)
                    })
                })
                .map(|(repository, _)| RepositoryHit {
                    repository,
                    key: repository_key(repository),
                })
                .collect(),
        );
    }
    let projection = match request.result_type {
        ResultType::FileMatch => FILE_MATCH,
        ResultType::FileName => FILE_NAME,
        ResultType::Repository => unreachable!(),
    };
    let modules: &[ModuleKey] = if query.module_text().is_empty() {
        &[]
    } else {
        &request.modules
    };
    let terms = query.ranking_terms();
    let mut hits = vec![];
    for shards in repositories.values() {
        let factors = factors(terms, &statistics(terms, shards));
        for reader in shards {
            for file in files(reader) {
                if truth(query, &file, request.max_file_bytes) != Truth::True {
                    continue;
                }
                let evidence: Vec<Evidence> = terms.iter().map(|t| evidence(t, &file)).collect();
                let rank = module_rank(modules, &file);
                let score = score(
                    &factors,
                    &evidence,
                    prior(file.traits, query.trait_preference()),
                    rank,
                );
                let relevance = relevance(score);
                let module_rank = rank.unwrap_or(MODULE_DEPTH as u32);
                hits.push(Hit {
                    key: order_key(projection, relevance, module_rank, &file.position),
                    position: file.position,
                    score,
                    relevance,
                    module_rank,
                });
            }
        }
    }
    hits.sort_by(|a, b| a.key.cmp(&b.key));
    Results::Files(hits)
}

/// The ranges a hit renders at most: the first of its ranges in file order.
pub const RENDER_RANGES: usize = 65_536;

/// The ranges of the file at `ordinal` of `reader`, a hit of `query`, before truncation by tier
/// ([`rendered`] without whether ranges were left out).
pub fn ranges(
    query: &PreparedQuery,
    reader: &ShardReader,
    ordinal: u32,
    max_file_bytes: usize,
) -> Vec<(u64, u64)> {
    rendered(query, reader, ordinal, max_file_bytes).0
}

/// The ranges of the file at `ordinal` of `reader`, a hit of `query`, before truncation by tier,
/// and whether ranges were left out of them; empty when its stored content is longer than
/// `max_file_bytes`. Its ranges are, distinct and in file order (by start, then by end):
/// - for each ranking term and each of its content forms, the range of the form at every token
///   start of the content where it begins, under the term's case ([`case_sensitive`]);
/// - the captured ranges, merged where they overlap: for each content phrase and regex of the
///   tree that is true with every node above it outside a negation, its occurrences (a phrase's
///   leftmost occurrences without overlap, as a byte search from the end of the previous one
///   finds them, under its case mode; a regex's non-empty matches as `regex::bytes` finds them),
///   and for each symbol-name leaf (other than a kind filter) true in the same way, the stored
///   name range of each declaration of the file that it matches on its own.
///
/// The first [`RENDER_RANGES`] of them, merged where they overlap, are the hit's ranges; ranges
/// were left out when it has more.
pub fn rendered(
    query: &PreparedQuery,
    reader: &ShardReader,
    ordinal: u32,
    max_file_bytes: usize,
) -> (Vec<(u64, u64)>, bool) {
    let file = File::new(reader, ordinal);
    assert_eq!(truth(query, &file, max_file_bytes), Truth::True, "a hit");
    if file.content_len > max_file_bytes {
        return (vec![], false);
    }
    let content = file.content;
    let mut found = vec![];
    for term in query.ranking_terms() {
        let case = case_sensitive(term);
        for form in term.content_forms() {
            for i in 0..content.len() {
                if token_start(content, i) && form_at(content, i, form.as_bytes(), case) {
                    found.push((i as u64, (i + form.len()) as u64));
                }
            }
        }
    }
    let oracle = file.oracle();
    let mut capture = vec![];
    captured(
        query,
        query.ast(),
        reader,
        &file,
        &oracle,
        max_file_bytes,
        &mut capture,
    );
    found.extend(merged(capture));
    found.sort_unstable();
    found.dedup();
    let dropped = found.len() > RENDER_RANGES;
    found.truncate(RENDER_RANGES);
    (merged(found), dropped)
}

/// `ranges` in file order, merged where they overlap.
fn merged(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = vec![];
    for (s, e) in ranges {
        match merged.last_mut() {
            Some(last) if s < last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// The ranges a hit keeps of `ranges`, the merged ranges of the file at `ordinal` of `reader` in
/// file order, under `max_ranges`: ranges by tier, then in file order, the first `max_ranges` of
/// them, listed in file order. A range's tier is 0 when a declaration of the file contains it and
/// it ends on the declaration's first line and the declaration's name contains its text ASCII
/// case-insensitively, 1 when a declaration contains it, otherwise 2; impl blocks are no
/// declarations.
pub fn kept_ranges(
    reader: &ShardReader,
    ordinal: u32,
    ranges: &[(u64, u64)],
    max_ranges: usize,
) -> Vec<(u64, u64)> {
    let view = reader.file(ordinal);
    let content = view.content();
    let declarations: Vec<_> = view
        .symbols()
        .map(|s| reader.symbol(s))
        .filter(|s| corfedo_search::content::canonical_kind(s.kind()).is_some())
        .map(|s| {
            let range = s.byte_range();
            let first_line_end = content[range.start() as usize..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(content.len(), |p| range.start() as usize + p)
                as u64;
            (
                range.start(),
                range.end(),
                first_line_end,
                s.name().to_ascii_lowercase(),
            )
        })
        .collect();
    let tier = |&(s, e): &(u64, u64)| {
        let text = String::from_utf8_lossy(&content[s as usize..e as usize]).to_ascii_lowercase();
        declarations
            .iter()
            .filter(|(start, end, _, _)| *start <= s && e <= *end)
            .map(|(_, _, first_line_end, name)| {
                if e <= *first_line_end && name.contains(text.as_str()) {
                    0
                } else {
                    1
                }
            })
            .min()
            .unwrap_or(2)
    };
    let mut ordered: Vec<(u8, (u64, u64))> = ranges.iter().map(|r| (tier(r), *r)).collect();
    ordered.sort();
    let mut kept: Vec<(u64, u64)> = ordered
        .into_iter()
        .take(max_ranges)
        .map(|(_, r)| r)
        .collect();
    kept.sort();
    kept
}

/// Whether `form` is at `i` of `text`, compared exactly when `case`, else ASCII
/// case-insensitively.
fn form_at(text: &[u8], i: usize, form: &[u8], case: bool) -> bool {
    text.get(i..i + form.len()).is_some_and(|window| {
        if case {
            window == form
        } else {
            window.eq_ignore_ascii_case(form)
        }
    })
}

/// Adds the ranges of the content and symbol-name leaves of `ast` that are true with every node
/// above them, outside a negation, for [`ranges`].
fn captured(
    query: &PreparedQuery,
    ast: &SearchAst,
    reader: &ShardReader,
    file: &File<'_>,
    oracle: &OracleFile,
    max_file_bytes: usize,
    found: &mut Vec<(u64, u64)>,
) {
    if node(query, ast, file, oracle, max_file_bytes) != Truth::True {
        return;
    }
    match ast {
        SearchAst::And(children) | SearchAst::Or(children) => {
            for child in children {
                captured(query, child, reader, file, oracle, max_file_bytes, found);
            }
        }
        SearchAst::Literal {
            text,
            field: None | Some(Field::Content),
            case_mode,
        } => {
            let case = match case_mode {
                CaseMode::Yes => true,
                CaseMode::No => false,
                CaseMode::Auto => text.bytes().any(|b| b.is_ascii_uppercase()),
            };
            let mut i = 0;
            while i + text.len() <= file.content.len() {
                if form_at(file.content, i, text.as_bytes(), case) {
                    found.push((i as u64, (i + text.len()) as u64));
                    i += text.len();
                } else {
                    i += 1;
                }
            }
        }
        SearchAst::Regex {
            pattern,
            field: None | Some(Field::Content),
            case_mode,
        } => {
            let case = match case_mode {
                CaseMode::Yes => true,
                CaseMode::No => false,
                CaseMode::Auto => substring_oracle::regex_uppercase(pattern),
            };
            let regex = regex::bytes::RegexBuilder::new(pattern)
                .case_insensitive(!case)
                .multi_line(true)
                .build()
                .expect("a valid regex");
            found.extend(
                regex
                    .find_iter(file.content)
                    .filter(|m| !m.is_empty())
                    .map(|m| (m.start() as u64, m.end() as u64)),
            );
        }
        SearchAst::Literal {
            field: Some(Field::SymbolName),
            ..
        }
        | SearchAst::Regex {
            field: Some(Field::SymbolName),
            ..
        }
        | SearchAst::Filter(FilterAst::SymbolName(_) | FilterAst::Symbol { .. }) => {
            let view = reader.file(file.position.file_ordinal);
            for symbol in view.symbols().map(|s| reader.symbol(s)) {
                let Some(kind) = corfedo_search::content::canonical_kind(symbol.kind()) else {
                    continue;
                };
                let single = OracleFile {
                    symbols: vec![(symbol.name().to_owned(), kind)],
                    ..oracle.clone()
                };
                if substring_oracle::evaluate(ast, &single).matched {
                    let name = symbol.name_range();
                    found.push((name.start(), name.end()));
                }
            }
        }
        _ => {}
    }
}

/// The files for which a query's tree is true, in total, per repository and per language label.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tally {
    pub files: u64,
    pub repositories: BTreeMap<RepositoryId, u64>,
    pub languages: BTreeMap<String, u64>,
}

/// The tally of `query` over `shards` under `max_file_bytes`.
pub fn tally(query: &PreparedQuery, shards: &[&ShardReader], max_file_bytes: usize) -> Tally {
    let mut out = Tally::default();
    for reader in shards {
        for file in files(reader) {
            if truth(query, &file, max_file_bytes) != Truth::True {
                continue;
            }
            out.files += 1;
            *out.repositories
                .entry(file.position.repository_id)
                .or_default() += 1;
            *out.languages.entry(file.language.to_owned()).or_default() += 1;
        }
    }
    out
}
