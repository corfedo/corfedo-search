//! Query builders, fixture repositories and result views the search tests share.
pub(crate) use crate::common::{
    Fixture, file, fixture, identity, literal_query, regex, repo, symbol,
};
pub(crate) use crate::reference::*;
pub(crate) use corfedo_discovery::ModuleKey;
pub(crate) use corfedo_extract::SymbolType;
pub(crate) use corfedo_model::FilePosition;
pub(crate) use corfedo_query::{CaseMode, Field, FilterAst, PreparedQuery, SearchAst};
pub(crate) use corfedo_search::{ResultType, SearchOptions};
pub(crate) use corfedo_shard::{FileInput, ShardReader};

pub(crate) fn text(words: &str) -> SearchAst {
    SearchAst::Text { text: words.into() }
}

pub(crate) fn and(children: Vec<SearchAst>) -> SearchAst {
    SearchAst::And(children)
}

pub(crate) fn or(children: Vec<SearchAst>) -> SearchAst {
    SearchAst::Or(children)
}

pub(crate) fn not(child: SearchAst) -> SearchAst {
    SearchAst::Not(Box::new(child))
}

pub(crate) fn prepare(ast: SearchAst) -> PreparedQuery {
    PreparedQuery::new(ast).unwrap()
}

pub(crate) fn go(path: &str, content: &str) -> FileInput {
    let mut f = file(path, content);
    f.language = "go".into();
    f
}

/// The shards of repository `id`, one per entry of `partitions`.
pub(crate) fn repository(id: u64, partitions: Vec<Vec<FileInput>>) -> Vec<Fixture> {
    let count = partitions.len() as u32;
    partitions
        .into_iter()
        .enumerate()
        .map(|(p, files)| fixture(identity(id, u128::from(id)), p as u32, count, files))
        .collect()
}

pub(crate) fn readers(fixtures: &[Fixture]) -> Vec<&ShardReader> {
    fixtures.iter().map(|f| &*f.reader).collect()
}

pub(crate) fn request<'a>(query: &'a PreparedQuery, fixtures: &'a [Fixture]) -> Request<'a> {
    Request {
        query,
        shards: readers(fixtures),
        result_type: ResultType::FileMatch,
        max_file_bytes: SearchOptions::default().max_file_bytes,
        modules: vec![],
    }
}

/// The file of `fixtures` at `path` in repository `id`.
pub(crate) fn at<'a>(fixtures: &'a [Fixture], id: u64, path: &str) -> File<'a> {
    fixtures
        .iter()
        .filter(|f| f.reference.content().repository_id == repo(id))
        .flat_map(|f| files(&f.reader))
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("{path} in repository {id}"))
}

pub(crate) fn path(fixtures: &[Fixture], position: &FilePosition) -> String {
    let f = fixtures
        .iter()
        .find(|f| {
            f.reference.content().repository_id == position.repository_id
                && f.reference.partition().unwrap().ordinal() == position.partition
        })
        .unwrap();
    f.reader.file(position.file_ordinal).path().to_owned()
}

/// The hits of `request` as paths and relevance, in order.
pub(crate) fn ranked(fixtures: &[Fixture], request: &Request<'_>) -> Vec<(String, i64)> {
    search(request)
        .hits()
        .iter()
        .map(|h| (path(fixtures, &h.position), h.relevance))
        .collect()
}

pub(crate) fn hits(fixtures: &[Fixture], query: &PreparedQuery) -> Vec<(String, i64)> {
    ranked(fixtures, &request(query, fixtures))
}

pub(crate) fn expected(hits: &[(&str, i64)]) -> Vec<(String, i64)> {
    hits.iter().map(|(p, r)| ((*p).to_owned(), *r)).collect()
}

pub(crate) fn rounded(score: f64) -> i64 {
    (score * 1_000_000.0).round() as i64
}

pub(crate) fn module(id: u64, directory: &str) -> ModuleKey {
    ModuleKey {
        repository_id: repo(id),
        directory: directory.into(),
    }
}

pub(crate) fn labelled(path: &str, language: &str, content: &str) -> FileInput {
    let mut f = file(path, content);
    f.language = language.into();
    f
}

pub(crate) fn path_regex(pattern: &str) -> SearchAst {
    SearchAst::Regex {
        pattern: pattern.into(),
        field: Some(Field::Path),
        case_mode: CaseMode::Auto,
    }
}

pub(crate) fn language(label: &str) -> SearchAst {
    SearchAst::Filter(FilterAst::Language(label.into()))
}
