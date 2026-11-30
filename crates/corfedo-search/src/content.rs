//! Scoped immutable content APIs. Every operation reads one registry snapshot.
use crate::{
    engine::select,
    registry::{LoadedShard, SearchSnapshot},
    *,
};
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::SymbolKind;
use corfedo_shard::{FileView, SymbolView};
use std::collections::BTreeMap;
pub const MAX_CONTENT_BYTES: usize = 1024 * 1024;
/// The declaration kind of a stored symbol; `None` for an impl block, which names the type it
/// implements and declares none of its own. Symbol-name matching, symbol lookup and definition
/// ranking consider declarations only.
pub fn canonical_kind(kind: SymbolType) -> Option<SymbolKind> {
    Some(match kind {
        SymbolType::Class => SymbolKind::Class,
        SymbolType::Interface => SymbolKind::Interface,
        SymbolType::Struct | SymbolType::Record => SymbolKind::Struct,
        SymbolType::Enum => SymbolKind::Enum,
        SymbolType::Method => SymbolKind::Method,
        SymbolType::Constructor => SymbolKind::Constructor,
        SymbolType::Function => SymbolKind::Function,
        SymbolType::Property => SymbolKind::Property,
        SymbolType::Variable | SymbolType::Output | SymbolType::Locals => SymbolKind::Variable,
        SymbolType::Const => SymbolKind::Constant,
        SymbolType::Macro => SymbolKind::Macro,
        SymbolType::TypeAlias => SymbolKind::Type,
        SymbolType::Module => SymbolKind::Module,
        SymbolType::Trait => SymbolKind::Trait,
        SymbolType::Resource | SymbolType::DataSource | SymbolType::Terraform => {
            SymbolKind::Resource
        }
        SymbolType::Impl => return None,
    })
}

/// The kind of a listed symbol.
pub fn record_kind(kind: SymbolType) -> SymbolRecordKind {
    canonical_kind(kind).map_or(SymbolRecordKind::Impl, SymbolRecordKind::Declaration)
}

pub fn normalize_symbol(ordinal: u32, s: SymbolView<'_>) -> SymbolRecord {
    SymbolRecord {
        ordinal,
        name: s.name().into(),
        kind: record_kind(s.kind()),
        range: s.byte_range(),
        parent_ordinal: s.parent(),
        start_line: s.lines().0,
        end_line: s.lines().1,
    }
}

fn active_shards<'a>(
    snapshot: &'a SearchSnapshot,
    scope: &ReadScope,
    build: &BuildPin,
) -> Result<&'a [LoadedShard], ReadStatus> {
    if !scope.contains_repository(build.repository_id) {
        return Err(ReadStatus::OutOfScope);
    }
    snapshot.active_build(build).ok_or(ReadStatus::StalePin)
}

/// Resolves a path in the build. Each shard's files are sorted by path, so a shard whose first
/// and last paths enclose the path is binary-searched; no order across partitions is assumed.
pub(crate) fn locate<'a>(
    snapshot: &'a SearchSnapshot,
    scope: &ReadScope,
    file: &FileReference,
) -> Result<(&'a LoadedShard, FileView<'a>, &'a [u8]), ReadStatus> {
    let path = file.path.as_str();
    for shard in active_shards(snapshot, scope, &file.build)? {
        let reader = &shard.reader;
        let count = reader.file_count();
        if count == 0 || path < reader.file(0).path() || path > reader.file(count - 1).path() {
            continue;
        }
        let (mut lo, mut hi) = (0, count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match reader.file(mid).path().cmp(path) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let entry = reader.file(mid);
                    return Ok((shard, entry, entry.content()));
                }
            }
        }
    }
    Err(ReadStatus::NotFound)
}

/// Resolves a search or hydration position relative to the build.
pub(crate) fn locate_position<'a>(
    snapshot: &'a SearchSnapshot,
    scope: &ReadScope,
    build: &BuildPin,
    position: FilePosition,
) -> Result<(&'a LoadedShard, FileView<'a>, &'a [u8]), ReadStatus> {
    let shard = active_shards(snapshot, scope, build)?
        .get(position.partition as usize)
        .ok_or(ReadStatus::StalePin)?;
    if position.file_ordinal >= shard.reader.file_count() {
        return Err(ReadStatus::NotFound);
    }
    let entry = shard.reader.file(position.file_ordinal);
    Ok((shard, entry, entry.content()))
}

/// One-based inclusive lines; `end == start - 1` is empty and an absent end reads to the file end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    start: u32,
    end: Option<u32>,
}

impl LineRange {
    pub fn new(start: u32, end: Option<u32>) -> Result<Self, SearchError> {
        if start == 0 || end.is_some_and(|end| end < start - 1) {
            return Err(SearchError::Invalid("line range"));
        }
        Ok(Self { start, end })
    }

    pub fn start(self) -> u32 {
        self.start
    }

    pub fn end(self) -> Option<u32> {
        self.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadRange {
    Bytes(ByteRange),
    Lines(LineRange),
}

#[derive(Debug, Clone)]
pub struct FileResponse {
    pub status: ReadStatus,
    pub file: FileReference,
    pub path: Option<String>,
    pub language: Option<String>,
    pub content: Vec<u8>,
    pub returned_range: Option<ByteRange>,
    pub file_size_bytes: u64,
    pub truncated: bool,
    /// One-based inclusive lines of the returned range; an empty range has
    /// `end_line == start_line - 1`.
    pub start_line: u32,
    pub end_line: u32,
    /// Lines in the file, counting a final line without a line break.
    pub line_count: u32,
    /// The returned range ends inside a line, before the file end.
    pub last_line_partial: bool,
    /// The file is above the file limit and its content is not stored; `file_size_bytes` is its size.
    pub content_omitted: bool,
}

#[derive(Debug, Clone)]
pub struct SymbolPage {
    pub status: ReadStatus,
    pub symbols: Vec<SymbolRecord>,
    pub continuation: Option<Vec<u8>>,
    pub execution: ExecutionSummary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub path: String,
    pub directory: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct TreePage {
    pub status: ReadStatus,
    pub entries: Vec<TreeEntry>,
    pub continuation: Option<Vec<u8>>,
    pub execution: ExecutionSummary,
}

fn scope_digest(scope: &ReadScope) -> [u8; 32] {
    digest("scope-v1", |w| w.scope(scope))
}

fn build_digest(build: &BuildPin) -> [u8; 32] {
    digest("builds-v1", |w| {
        w.u64(1);
        w.build(build);
    })
}

fn cursor(
    continuation: Option<&[u8]>,
    operation: u8,
    scope: &ReadScope,
    intent: [u8; 32],
    build: &BuildPin,
) -> Result<Option<CursorPosition>, SearchError> {
    if let Some(c) = continuation.map(decode_cursor).transpose()? {
        if c.position.operation() != operation || c.intent != intent {
            return Err(ContinuationError::Invalid.into());
        }
        if c.scope != scope_digest(scope) {
            return Err(ContinuationError::ScopeChanged.into());
        }
        if c.snapshot != build_digest(build) {
            return Err(ContinuationError::StaleSnapshot.into());
        }
        return Ok(Some(c.position));
    }
    Ok(None)
}

impl SearchEngine {
    pub fn read_file(
        &self,
        scope: &ReadScope,
        file: &FileReference,
        range: Option<ReadRange>,
        max_bytes: usize,
    ) -> Result<FileResponse, SearchError> {
        validate_scope(scope)?;
        if max_bytes == 0 || max_bytes > MAX_CONTENT_BYTES {
            return Err(SearchError::Invalid("file byte bound"));
        }
        let snapshot = self.registry().snapshot(scope.tenant_id());
        let mut response = FileResponse {
            status: ReadStatus::NotFound,
            file: file.clone(),
            path: None,
            language: None,
            content: vec![],
            returned_range: None,
            file_size_bytes: 0,
            truncated: false,
            start_line: 0,
            end_line: 0,
            line_count: 0,
            last_line_partial: false,
            content_omitted: false,
        };
        let (entry, bytes) = match locate(&snapshot, scope, file) {
            Err(status) => {
                response.status = status;
                return Ok(response);
            }
            Ok((_, entry, bytes)) => (entry, bytes),
        };
        let len = bytes.len() as u64;
        // Line offsets hold 0 and the offset after every line break.
        let lines = entry.line_offsets();
        let line_count = lines.partition_point(|o| u64::from(o) < len) as u32;
        let line_start = |line: u32| lines.get(line as usize - 1).map_or(len, u64::from);
        let (start, wanted_end, by_lines) = match range {
            None => (0, len, true),
            Some(ReadRange::Bytes(r)) if r.end() <= len => (r.start(), r.end(), false),
            Some(ReadRange::Lines(r)) if r.start() <= line_count + 1 => {
                let last = r.end().map_or(line_count, |end| end.min(line_count));
                let start = line_start(r.start());
                let end = if last < r.start() {
                    start
                } else {
                    line_start(last + 1)
                };
                (start, end, true)
            }
            Some(_) => {
                response.status = ReadStatus::InvalidReference;
                return Ok(response);
            }
        };
        let mut end = wanted_end.min(start + max_bytes as u64);
        if by_lines && end < wanted_end {
            // End after the last complete line that fits; a longer first line stays partial.
            let boundary = u64::from(
                lines
                    .get(lines.partition_point(|o| u64::from(o) <= end) - 1)
                    .expect("line offsets start at 0"),
            );
            if boundary > start {
                end = boundary;
            }
        }
        let line = |byte: u64| lines.partition_point(|o| u64::from(o) <= byte) as u32;
        response.content = bytes[start as usize..end as usize].to_vec();
        response.returned_range = Some(ByteRange::new(start, end)?);
        response.file_size_bytes = entry.size_bytes();
        response.content_omitted = entry.content_omitted();
        response.truncated = end < wanted_end;
        // A line read starts on the requested line, also when it is empty at the file end.
        response.start_line = match range {
            Some(ReadRange::Lines(r)) => r.start(),
            _ => line(start),
        };
        response.end_line = if end > start {
            line(end - 1)
        } else {
            response.start_line - 1
        };
        response.line_count = line_count;
        response.last_line_partial = end > start && end < len && bytes[end as usize - 1] != b'\n';
        response.status = ReadStatus::Found;
        response.path = Some(entry.path().into());
        response.language = Some(entry.language().into());
        Ok(response)
    }

    pub fn list_symbols(
        &self,
        scope: &ReadScope,
        file: &FileReference,
        page_size: usize,
        continuation: Option<&[u8]>,
        budget: ExecutionBudget,
        cancellation: Cancellation,
    ) -> Result<SymbolPage, SearchError> {
        validate_scope(scope)?;
        budget.validate()?;
        if page_size == 0 || page_size > MAX_PAGE_SIZE {
            return Err(SearchError::Invalid("symbol page size"));
        }
        let intent = digest("symbols-intent-v2", |w| {
            w.u64(file.build.repository_id.get());
            w.string(file.path.as_str());
        });
        let last = match cursor(continuation, 1, scope, intent, &file.build)? {
            Some(CursorPosition::Symbols(last)) => Some(last),
            None => None,
            _ => return Err(ContinuationError::Invalid.into()),
        };
        let snapshot = self.registry().snapshot(scope.tenant_id());
        let mut meter = WorkMeter::new(budget, cancellation)?;
        let (shard, entry, _) = match locate(&snapshot, scope, file) {
            Ok(v) => v,
            Err(status) => {
                if continuation.is_some()
                    && matches!(status, ReadStatus::StalePin | ReadStatus::Unavailable)
                {
                    return Err(ContinuationError::StaleSnapshot.into());
                }
                return Ok(SymbolPage {
                    status,
                    symbols: vec![],
                    continuation: None,
                    execution: meter.finish(),
                });
            }
        };
        if last.is_some_and(|i| i as usize >= entry.symbols().len()) {
            return Err(ContinuationError::Invalid.into());
        }
        let start = last.map_or(0, |i| i as usize + 1);
        let end = (start + page_size).min(entry.symbols().len());
        let mut symbols = Vec::with_capacity(end - start);
        let mut response_remaining = MAX_RESPONSE_BYTES;
        for i in start..end {
            let symbol = shard.reader.symbol(entry.symbols().start + i as u32);
            let row_bytes = symbol.name_bytes().len() + 128;
            if row_bytes > response_remaining {
                meter.summary_mut().mark(PartialReason::OutputTruncated);
                break;
            }
            response_remaining -= row_bytes;
            if !meter.spend(row_bytes as u64) {
                break;
            }
            symbols.push(normalize_symbol(i as u32, symbol));
        }
        let continuation = if meter.summary().complete() && end < entry.symbols().len() {
            Some(encode_cursor(&ReadCursor {
                scope: scope_digest(scope),
                intent,
                snapshot: build_digest(&file.build),
                position: CursorPosition::Symbols((end - 1) as u32),
            })?)
        } else {
            None
        };
        Ok(SymbolPage {
            status: ReadStatus::Found,
            symbols,
            continuation,
            execution: meter.finish(),
        })
    }

    pub fn list_tree(
        &self,
        request: &ListTreeRequest,
        cancellation: Cancellation,
    ) -> Result<TreePage, SearchError> {
        let scope = &request.scope;
        let build = &request.build;
        let directory = request.directory.as_str();
        let page_size = request.page_size;
        let continuation = request.continuation.as_deref();
        let budget = request.budget;

        validate_scope(scope)?;
        budget.validate()?;
        if page_size == 0 || page_size > MAX_PAGE_SIZE {
            return Err(SearchError::Invalid("tree bounds"));
        }
        if !directory.is_empty() {
            RepositoryPath::new(directory.into())?;
        }

        let intent = digest("tree-intent-v3", |w| w.string(directory));
        // Entries are ordered by this key: directories before files, each by path.
        let last = match cursor(continuation, 2, scope, intent, build)? {
            Some(CursorPosition::Tree { directory, path }) => {
                RepositoryPath::new(path.clone()).map_err(|_| ContinuationError::Invalid)?;
                Some((!directory, path))
            }
            None => None,
            _ => return Err(ContinuationError::Invalid.into()),
        };

        let snapshot = self.registry().snapshot(scope.tenant_id());
        let selected = match select(&snapshot, scope, std::slice::from_ref(build)) {
            Ok(shards) => shards,
            Err(SearchError::MissingBuilds) => {
                if continuation.is_some() {
                    return Err(ContinuationError::StaleSnapshot.into());
                }
                return Ok(TreePage {
                    status: ReadStatus::StalePin,
                    entries: vec![],
                    continuation: None,
                    execution: ExecutionSummary::default(),
                });
            }
            Err(error) => return Err(error),
        };

        let prefix = if directory.is_empty() {
            String::new()
        } else {
            format!("{directory}/")
        };
        let mut meter = WorkMeter::new(budget, cancellation)?;
        let mut entries: BTreeMap<(bool, String), TreeEntry> = BTreeMap::new();
        // Each shard's files are sorted by path, so the paths below `prefix` form one range, and
        // the paths below `prefix + child + "/"` end at the first path not below
        // `prefix + child + "0"`. The listing's order differs from file order (`a.b/x` precedes
        // `a/x`, while `a` precedes `a.b`), so until the cursor reaches the files every child of
        // the range is visited, seeking past each subdirectory. Files follow listing order, so
        // once the cursor is on a file the scan starts at it and stops after a page.
        let files_only = last.as_ref().is_some_and(|(file, _)| *file);
        'shards: for shard in selected {
            meter.summary_mut().artifacts_examined += 1;
            let reader = &shard.reader;
            let count = reader.file_count();
            let start = match &last {
                Some((_, path)) if files_only => path.as_str(),
                _ => prefix.as_str(),
            };
            let Some(mut i) = seek(reader, 0, count, start, &mut meter) else {
                break 'shards;
            };
            let mut files = 0;
            while i < count {
                let f = reader.file(i);
                if !meter.spend(f.path().len() as u64 + 1) {
                    break 'shards;
                }
                let Some(rest) = f.path().strip_prefix(&prefix) else {
                    break;
                };
                i += 1;
                let (path, dir) = if let Some((child, _)) = rest.split_once('/') {
                    let Some(next) =
                        seek(reader, i, count, &format!("{prefix}{child}0"), &mut meter)
                    else {
                        break 'shards;
                    };
                    i = next;
                    (format!("{prefix}{child}"), true)
                } else {
                    (f.path().to_owned(), false)
                };

                // Entries at or before the cursor were listed on an earlier page.
                let key = (!dir, path);
                if last.as_ref().is_some_and(|last| key <= *last) {
                    continue;
                }
                if entries.contains_key(&(dir, key.1.clone())) {
                    return Err(SearchError::Invalid("file/directory conflict"));
                }

                // One file more than a page tells whether another page follows; later files are
                // skipped, and a scan that started at the cursor file stops.
                if !dir {
                    if files > page_size {
                        if files_only {
                            break;
                        }
                        continue;
                    }
                    files += 1;
                }

                // Keep the first page_size + 1 entries in listing order.
                let value = TreeEntry {
                    path: key.1.clone(),
                    directory: dir,
                    size_bytes: if dir { 0 } else { f.size_bytes() },
                };
                entries.entry(key).or_insert(value);
                if entries.len() > page_size + 1 {
                    entries.pop_last();
                }
                meter.summary_mut().retained_results =
                    meter.summary().retained_results.max(entries.len());
            }
        }

        let more = entries.len() > page_size;
        if more {
            entries.pop_last();
        }

        // Each entry counts its path plus a 1 KiB allowance against the response size limit.
        let mut response_bytes = 0usize;
        let mut bounded_entries = BTreeMap::new();
        for (key, value) in entries {
            response_bytes += value.path.len() + 1024;
            if response_bytes > crate::types::MAX_RESPONSE_BYTES {
                meter.summary_mut().mark(PartialReason::OutputTruncated);
                break;
            }
            bounded_entries.insert(key, value);
        }
        let entries = bounded_entries;

        let continuation = if more && meter.summary().complete() {
            entries
                .last_key_value()
                .map(|((file, path), _)| {
                    encode_cursor(&ReadCursor {
                        scope: scope_digest(scope),
                        intent,
                        snapshot: build_digest(build),
                        position: CursorPosition::Tree {
                            directory: !file,
                            path: path.clone(),
                        },
                    })
                })
                .transpose()?
        } else {
            None
        };

        Ok(TreePage {
            status: ReadStatus::Found,
            entries: entries.into_values().collect(),
            continuation,
            execution: meter.finish(),
        })
    }
}

/// The first file ordinal in `lo..hi` whose path is not below `key` in byte order, or `None`
/// when the meter runs out. Probes gallop from `lo` before a binary search, so a nearby ordinal
/// costs a few probes, and each probed record spends work.
fn seek(
    reader: &corfedo_shard::ShardReader,
    mut lo: u32,
    mut hi: u32,
    key: &str,
    meter: &mut WorkMeter,
) -> Option<u32> {
    let below = |ordinal: u32, meter: &mut WorkMeter| {
        let path = reader.file(ordinal).path();
        meter.spend(path.len() as u64 + 1).then(|| path < key)
    };
    let mut step = 1;
    while lo < hi {
        let probe = lo + (step - 1).min(hi - lo - 1);
        if !below(probe, meter)? {
            hi = probe;
            break;
        }
        lo = probe + 1;
        step *= 2;
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if below(mid, meter)? {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Some(lo)
}

#[derive(Debug, Clone)]
pub struct ReadFileRequest {
    pub scope: ReadScope,
    pub file: FileReference,
    pub range: Option<ReadRange>,
    pub max_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct ListSymbolsRequest {
    pub scope: ReadScope,
    pub file: FileReference,
    pub page_size: usize,
    pub continuation: Option<Vec<u8>>,
    pub budget: ExecutionBudget,
}

#[derive(Debug, Clone)]
pub struct ListTreeRequest {
    pub scope: ReadScope,
    pub build: BuildPin,
    pub directory: String,
    pub page_size: usize,
    pub continuation: Option<Vec<u8>>,
    pub budget: ExecutionBudget,
}

#[derive(Debug, Clone)]
pub struct ReadChunksRequest {
    pub scope: ReadScope,
    pub file: FileReference,
    pub spans: Vec<ByteRange>,
    pub options: crate::chunks::ChunkOptions,
    pub budget: ExecutionBudget,
}

#[derive(Debug, Clone)]
pub struct ChunkResponse {
    pub status: ReadStatus,
    pub page: Option<crate::chunks::ChunkPage>,
    pub execution: ExecutionSummary,
}

impl SearchEngine {
    pub fn read_chunks(
        &self,
        request: &ReadChunksRequest,
        cancellation: Cancellation,
    ) -> Result<ChunkResponse, SearchError> {
        validate_scope(&request.scope)?;
        request.budget.validate()?;
        let o = request.options;
        if request.spans.len() > 1000
            || o.max_bytes == 0
            || o.max_bytes > MAX_CONTENT_BYTES
            || o.max_chunks == 0
            || o.max_chunks > 100
            || o.context_lines > 1000
        {
            return Err(SearchError::Invalid("chunk bounds"));
        }
        let snapshot = self.registry().snapshot(request.scope.tenant_id());
        let mut meter = WorkMeter::new(request.budget, cancellation)?;
        match locate(&snapshot, &request.scope, &request.file) {
            Err(status) => Ok(ChunkResponse {
                status,
                page: None,
                execution: meter.finish(),
            }),
            Ok((_, file, _bytes)) => {
                if !meter.spend(request.spans.len() as u64 + o.max_bytes as u64) {
                    return Ok(ChunkResponse {
                        status: ReadStatus::Unavailable,
                        page: None,
                        execution: meter.finish(),
                    });
                }
                let page = crate::chunks::build_mapped_chunks(file, &request.spans, &[], o)?;
                Ok(ChunkResponse {
                    status: ReadStatus::Found,
                    page: Some(page),
                    execution: meter.finish(),
                })
            }
        }
    }
}
