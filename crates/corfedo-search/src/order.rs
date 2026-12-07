//! Order keys: a result's place in its projection's order as bytes that compare, as unsigned
//! bytes, like the ranks they encode, so results of any node merge by their keys alone. The first
//! byte names the projection; fields follow big-endian at fixed widths, and relevance is stored as
//! `i64::MAX - relevance` so that higher relevance sorts first. Parsing checks the shape only: a
//! key of another projection or layout does not parse.
use crate::{HitIdentity, RankKey, RepositoryRank, SymbolIdentity, SymbolRank};
use corfedo_discovery::{ModuleKey, RankedModule};
use corfedo_model::{FilePosition, RepositoryId};

pub const FILE_MATCH: u8 = 1;
pub const FILE_NAME: u8 = 2;
pub const REPOSITORY: u8 = 3;
pub const USAGE: u8 = 4;
pub const SYMBOL: u8 = 5;
pub const TALLY: u8 = 6;
pub const MODULE: u8 = 7;

const POSITION_LEN: usize = 16;
const RANK_LEN: usize = 8 + 4 + POSITION_LEN;
const RANKED_LEN: usize = 1 + RANK_LEN;
/// A file result of `projection`, the file-match or the file-name projection: relevance
/// descending, module rank, file position.
pub fn ranked(projection: u8, rank: &RankKey) -> Vec<u8> {
    let mut key = Vec::with_capacity(RANKED_LEN);
    key.push(projection);
    rank_key(&mut key, rank);
    key
}

/// A search's file result key of `projection`. Its module rank is below
/// [`crate::MODULE_DEPTH`], or that depth for a file without a ranked module.
pub fn parse_ranked(projection: u8, key: &[u8]) -> Option<RankKey> {
    if key.len() != RANKED_LEN || key[0] != projection {
        return None;
    }
    parse_rank_key(&key[1..]).filter(|rank| rank.module_rank <= crate::score::MODULE_DEPTH as u32)
}

fn rank_key(key: &mut Vec<u8>, rank: &RankKey) {
    key.extend(inverted(rank.relevance));
    key.extend(rank.module_rank.to_be_bytes());
    position(key, &rank.identity.file);
}

fn parse_rank_key(bytes: &[u8]) -> Option<RankKey> {
    let relevance = relevance(&bytes[..8])?;
    let module_rank = u32::from_be_bytes(bytes[8..12].try_into().ok()?);
    let file = parse_position(&bytes[12..])?;
    Some(RankKey::new(relevance, module_rank, HitIdentity { file }))
}

/// A repository result: repository ID.
pub fn repository(rank: &RepositoryRank) -> Vec<u8> {
    let mut key = Vec::with_capacity(9);
    key.push(REPOSITORY);
    key.extend(rank.identity.get().to_be_bytes());
    key
}

pub fn parse_repository(key: &[u8]) -> Option<RepositoryRank> {
    if key.len() != 9 || key[0] != REPOSITORY {
        return None;
    }
    Some(RepositoryRank {
        relevance: 0,
        identity: RepositoryId::new(u64::from_be_bytes(key[1..].try_into().ok()?)).ok()?,
    })
}

/// A usage result or scan position: file position.
pub fn usage(file: &FilePosition) -> Vec<u8> {
    let mut key = Vec::with_capacity(1 + POSITION_LEN);
    key.push(USAGE);
    position(&mut key, file);
    key
}

pub fn parse_usage(key: &[u8]) -> Option<FilePosition> {
    if key.len() != 1 + POSITION_LEN || key[0] != USAGE {
        return None;
    }
    parse_position(&key[1..])
}

/// A tally position: file position.
pub fn tally(file: &FilePosition) -> Vec<u8> {
    let mut key = Vec::with_capacity(1 + POSITION_LEN);
    key.push(TALLY);
    position(&mut key, file);
    key
}

pub fn parse_tally(key: &[u8]) -> Option<FilePosition> {
    if key.len() != 1 + POSITION_LEN || key[0] != TALLY {
        return None;
    }
    parse_position(&key[1..])
}

const SYMBOL_LEN: usize = 1 + 8 + POSITION_LEN + 4;
/// A declaration hit: relevance descending, file position, symbol ordinal.
pub fn symbol(rank: &SymbolRank) -> Vec<u8> {
    let mut key = Vec::with_capacity(SYMBOL_LEN);
    key.push(SYMBOL);
    key.extend(inverted(rank.relevance));
    position(&mut key, &rank.identity.file);
    key.extend(rank.identity.ordinal.to_be_bytes());
    key
}

pub fn parse_symbol(key: &[u8]) -> Option<SymbolRank> {
    if key.len() != SYMBOL_LEN || key[0] != SYMBOL {
        return None;
    }
    Some(SymbolRank {
        relevance: relevance(&key[1..9])?,
        identity: SymbolIdentity {
            file: parse_position(&key[9..25])?,
            ordinal: u32::from_be_bytes(key[25..].try_into().ok()?),
        },
    })
}

const MODULE_PREFIX: usize = 1 + 4 + 8;
/// A ranked module of a module ranking across nodes: score descending, repository ID, directory,
/// the order of [`RankedModule::rank_order`]. The score's bits are mapped so that their unsigned
/// order is `f32::total_cmp`'s (a negative score's bits inverted, a positive score's sign bit
/// set) and stored inverted; the directory's UTF-8 bytes end the key, so a directory that is a
/// prefix of another sorts first, as strings do.
pub fn module(module: &RankedModule) -> Vec<u8> {
    let mut key = Vec::with_capacity(MODULE_PREFIX + module.key.directory.len());
    key.push(MODULE);
    let bits = module.score.to_bits();
    let ascending = if bits >> 31 == 1 {
        !bits
    } else {
        bits | 1 << 31
    };
    key.extend((!ascending).to_be_bytes());
    key.extend(module.key.repository_id.get().to_be_bytes());
    key.extend(module.key.directory.as_bytes());
    key
}

/// The ranked module of a [`module`] key with its score's bits.
pub fn parse_module(key: &[u8]) -> Option<RankedModule> {
    if key.len() < MODULE_PREFIX || key[0] != MODULE {
        return None;
    }
    let ascending = !u32::from_be_bytes(key[1..5].try_into().ok()?);
    let bits = if ascending >> 31 == 1 {
        ascending & !(1 << 31)
    } else {
        !ascending
    };
    Some(RankedModule {
        key: ModuleKey {
            repository_id: RepositoryId::new(u64::from_be_bytes(key[5..13].try_into().ok()?))
                .ok()?,
            directory: String::from_utf8(key[MODULE_PREFIX..].to_vec()).ok()?,
        },
        score: f32::from_bits(bits),
    })
}

fn inverted(relevance: i64) -> [u8; 8] {
    debug_assert!(relevance >= 0, "ranked relevance");
    ((i64::MAX - relevance.max(0)) as u64).to_be_bytes()
}

fn relevance(bytes: &[u8]) -> Option<i64> {
    let inverted = i64::try_from(u64::from_be_bytes(bytes.try_into().ok()?)).ok()?;
    Some(i64::MAX - inverted)
}

fn position(key: &mut Vec<u8>, file: &FilePosition) {
    key.extend(file.repository_id.get().to_be_bytes());
    key.extend(file.partition.to_be_bytes());
    key.extend(file.file_ordinal.to_be_bytes());
}

fn parse_position(bytes: &[u8]) -> Option<FilePosition> {
    Some(FilePosition {
        repository_id: RepositoryId::new(u64::from_be_bytes(bytes[..8].try_into().ok()?)).ok()?,
        partition: u32::from_be_bytes(bytes[8..12].try_into().ok()?),
        file_ordinal: u32::from_be_bytes(bytes[12..16].try_into().ok()?),
    })
}
