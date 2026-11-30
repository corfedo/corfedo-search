//! Metered reads of posting lists: the posting families a requirement is evaluated against,
//! prefix unions over a key range and its tail list, and rarest-first intersections of the lists
//! of several keys.
use super::sets::Candidates;
use corfedo_model::WorkMeter;
use corfedo_shard::{
    ContentUnits, Cursor, PostingIndex, PostingList, ShardReader, grams, layout::u64_at,
};

/// The posting families a leaf's requirement is evaluated against: content quadgrams
/// with their tail grams, or the trigrams of symbol names or paths.
#[derive(Clone, Copy)]
pub(crate) struct Postings<'a> {
    pub(crate) keys: PostingIndex<'a>,
    pub(crate) tail: Option<PostingIndex<'a>>,
    /// The units `keys` lists, when it lists content units rather than the requirement's
    /// universe: requirements project them to files.
    pub(crate) units: Option<&'a ContentUnits>,
}

impl<'a> Postings<'a> {
    pub(crate) fn content(reader: &'a ShardReader) -> Self {
        let content = reader.content_postings();
        Self {
            keys: content.quad,
            tail: Some(content.tail),
            units: Some(reader.content_units()),
        }
    }

    pub(crate) fn trigrams(keys: PostingIndex<'a>) -> Self {
        Self {
            keys,
            tail: None,
            units: None,
        }
    }

    /// The universe requirements are evaluated in: files when `keys` lists units.
    pub(super) fn universe(&self) -> u32 {
        self.units
            .map_or(self.keys.universe(), |units| units.file_count())
    }
}

/// Work units of decoding `list` whole: its ordinals, or its bitmap words.
pub(crate) fn decode_cost(list: PostingList<'_>) -> u64 {
    match list {
        PostingList::Bitmap { words, .. } => words.len() as u64 / 8,
        list => u64::from(list.len()),
    }
}

/// Calls `insert` for every ordinal of the quadgram lists in the key range of `prefix`
/// and of its tail list.
pub(crate) fn prefix_union(
    postings: Postings<'_>,
    prefix: u32,
    meter: &mut WorkMeter,
    mut insert: impl FnMut(u32),
) -> Option<()> {
    let (first, last) = grams::prefix_range(prefix);
    if !meter.spend(postings.keys.lookup_cost()) {
        return None;
    }
    let tail = match postings.tail {
        Some(tail) => {
            if !meter.spend(tail.lookup_cost()) {
                return None;
            }
            tail.lookup(prefix)
        }
        None => None,
    };
    let lists = postings.keys.range(first, last).map(|(_, list)| list);
    for list in lists.chain(tail) {
        if !meter.spend(1 + decode_cost(list)) {
            return None;
        }
        list.iter().for_each(&mut insert);
    }
    Some(())
}

/// Intersects the posting lists of `keys`, rarest first; an absent key empties the
/// result. `cursors` is caller-owned scratch.
pub(crate) fn conjunction<'a>(
    index: PostingIndex<'a>,
    keys: &[u32],
    cursors: &mut Vec<Cursor<'a>>,
    meter: &mut WorkMeter,
) -> Option<Candidates> {
    let universe = index.universe();
    if keys.is_empty() {
        return Some(Candidates::All(universe));
    }
    cursors.clear();
    for key in keys {
        if !meter.spend(index.lookup_cost()) {
            return None;
        }
        let Some(list) = index.lookup(*key) else {
            return Some(Candidates::Empty(universe));
        };
        if cursors.capacity() < keys.len() {
            if !meter.spend(std::mem::size_of::<Cursor<'_>>() as u64 * keys.len() as u64) {
                return None;
            }
            cursors.reserve_exact(keys.len());
        }
        cursors.push(list.cursor());
    }
    intersect(universe, cursors, meter)
}

/// Calls `found` for every ordinal on the posting lists of all `keys`, ascending: the rarest
/// list is walked and the others are sought. An absent key finds none. `keys` is not empty.
pub(crate) fn conjunction_each<'a>(
    index: PostingIndex<'a>,
    keys: &[u32],
    meter: &mut WorkMeter,
    found: impl FnMut(u32, &mut WorkMeter) -> Option<()>,
) -> Option<()> {
    debug_assert!(!keys.is_empty());
    if !meter.spend(std::mem::size_of::<Cursor<'_>>() as u64 * keys.len() as u64) {
        return None;
    }
    let mut cursors = Vec::with_capacity(keys.len());
    for key in keys {
        if !meter.spend(index.lookup_cost()) {
            return None;
        }
        let Some(list) = index.lookup(*key) else {
            return Some(());
        };
        cursors.push(list.cursor());
    }
    if !meter.spend(cursors.len() as u64 * (1 + cursors.len().max(1).ilog2() as u64)) {
        return None;
    }
    cursors.sort_unstable_by_key(|c| c.list().len());
    let (seed, rest) = cursors.split_first_mut().expect("one list");
    shared_ordinals(seed.list(), rest, meter, found)
}

/// The most values a seek of an ordinal walk examines per reservation.
pub(crate) const SEEK_CHUNK: u64 = 64;
/// Calls `found` for every ordinal of `seed` that every list of `rest` holds, ascending. One unit
/// per seed ordinal and one per value or word a seek examines; each read is reserved before it,
/// and the part it did not read is refunded. A seek runs in calls of at most [`SEEK_CHUNK`]
/// values, or fewer when its cursor's bound ([`Cursor::seek_bound`]) is lower, each reserved
/// before it, so a reservation exceeds the work it pays for by less than a chunk. The walk ends after the seed's cardinality, so its end takes no unit. A bitmap seed
/// has fewer words than ordinals (a list is a bitmap only when that is smaller than its varints),
/// so a unit for each of its ordinals is reserved before its first word is read, and those of
/// the ordinals a stop leaves unread are refunded; any other seed reads one ordinal per unit.
fn shared_ordinals(
    seed: PostingList<'_>,
    rest: &mut [Cursor<'_>],
    meter: &mut WorkMeter,
    mut found: impl FnMut(u32, &mut WorkMeter) -> Option<()>,
) -> Option<()> {
    let count = u64::from(seed.len());
    let bitmap = matches!(seed, PostingList::Bitmap { .. });
    if count == 0 || (bitmap && !meter.spend(count)) {
        return (count == 0).then_some(());
    }
    let mut ordinals = seed.iter();
    let mut read = 0;
    let walked = (|| {
        'seed: while read < count {
            if !bitmap && !meter.spend(1) {
                return None;
            }
            let ordinal = ordinals
                .next()
                .expect("a validated list holds its cardinality");
            read += 1;
            for cursor in rest.iter_mut() {
                let hit = loop {
                    let chunk = cursor.seek_bound().min(SEEK_CHUNK);
                    if !meter.spend(chunk) {
                        return None;
                    }
                    let before = cursor.decoded();
                    let hit = cursor.seek_within(ordinal, chunk);
                    meter.refund(chunk - (cursor.decoded() - before));
                    if let Some(hit) = hit {
                        break hit;
                    }
                };
                if !hit {
                    continue 'seed;
                }
            }
            found(ordinal, meter)?;
        }
        Some(())
    })();
    if bitmap && walked.is_none() {
        meter.refund(count - read);
    }
    walked
}

fn intersect(
    universe: u32,
    cursors: &mut [Cursor<'_>],
    meter: &mut WorkMeter,
) -> Option<Candidates> {
    if !meter.spend(cursors.len() as u64 * (1 + cursors.len().max(1).ilog2() as u64)) {
        return None;
    }
    cursors.sort_unstable_by_key(|c| c.list().len());
    let mut out = Candidates::bitmap(universe, meter)?;
    let Candidates::Bits(result) = &mut out else {
        unreachable!()
    };
    let (seed, rest) = cursors.split_first_mut().expect("one list");
    if let PostingList::Bitmap { words, .. } = seed.list()
        && rest
            .iter()
            .all(|c| matches!(c.list(), PostingList::Bitmap { .. }))
    {
        for (i, raw) in words.as_chunks::<8>().0.iter().enumerate() {
            if !meter.spend(1 + rest.len() as u64) {
                return None;
            }
            let mut word = u64_at(raw, 0);
            for cursor in rest.iter() {
                if let PostingList::Bitmap { words, .. } = cursor.list() {
                    word &= words.get(i * 8..i * 8 + 8).map_or(0, |w| u64_at(w, 0));
                }
            }
            result.words[i] = word;
        }
    } else {
        shared_ordinals(seed.list(), rest, meter, |ordinal, _| {
            result.set(ordinal, true);
            Some(())
        })?;
    }
    Some(out.normalize())
}
