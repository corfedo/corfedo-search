//! ASCII-folded gram keys for conservative candidate selection.
//!
//! Folding maps `A–Z` to `a–z` and leaves every other byte unchanged. Keys pack the
//! folded bytes big-endian, so the quadgrams that start with a 3-byte string `p` form the
//! contiguous key range `[p << 8, p << 8 | 0xFF]`.

/// Folded trigram key of three bytes (< 2^24).
#[inline]
pub fn trigram_key(a: u8, b: u8, c: u8) -> u32 {
    (u32::from(a.to_ascii_lowercase()) << 16)
        | (u32::from(b.to_ascii_lowercase()) << 8)
        | u32::from(c.to_ascii_lowercase())
}

/// Folded trigram keys of every 3-byte window, with repeats.
pub fn trigram_keys(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    bytes.windows(3).map(|w| trigram_key(w[0], w[1], w[2]))
}

/// Folded quadgram keys of every 4-byte window, with repeats.
pub fn quadgram_keys(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    let mut key = 0u32;
    bytes.iter().enumerate().filter_map(move |(i, b)| {
        key = (key << 8) | u32::from(b.to_ascii_lowercase());
        (i >= 3).then_some(key)
    })
}

/// The folded last three bytes of a text of at least three bytes.
pub fn tail_key(bytes: &[u8]) -> Option<u32> {
    match *bytes {
        [.., a, b, c] => Some(trigram_key(a, b, c)),
        _ => None,
    }
}

/// The quadgram key range of texts that continue a 3-byte prefix key.
pub fn prefix_range(prefix: u32) -> (u32, u32) {
    (prefix << 8, (prefix << 8) | 0xFF)
}

/// Superindex key of a file language label: the 32-bit FNV-1a hash of the ASCII-folded label,
/// so labels that match up to ASCII case share a key. Labels that collide share a key's list.
pub fn language_key(label: &[u8]) -> u32 {
    folded_fnv1a(label)
}

fn folded_fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |hash: u32, b| {
        (hash ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(0x0100_0193)
    })
}

/// Bytes between the starts of a searched file's content posting units.
pub const UNIT_BYTES: usize = 32 * 1024;
/// Bytes a unit extends into the next one.
pub const UNIT_OVERLAP: usize = 256;
/// The longest text that lies inside the unit where it starts, wherever it starts: a unit
/// holds every quadgram of such a text.
pub const UNIT_TEXT_BYTES: usize = UNIT_OVERLAP + 1;
/// Content posting units of a searched file of `len` bytes: one up to
/// `UNIT_BYTES + UNIT_OVERLAP` bytes.
pub fn unit_count(len: usize) -> u32 {
    if len <= UNIT_BYTES + UNIT_OVERLAP {
        1
    } else {
        (len - UNIT_OVERLAP).div_ceil(UNIT_BYTES) as u32
    }
}

/// The content bytes of unit `k` of a searched file of `len` bytes: from `k · UNIT_BYTES`
/// for `UNIT_BYTES + UNIT_OVERLAP` bytes, the last unit to the end of the file.
pub fn unit_range(k: u32, len: usize) -> std::ops::Range<usize> {
    let start = k as usize * UNIT_BYTES;
    if k + 1 == unit_count(len) {
        start..len
    } else {
        start..start + UNIT_BYTES + UNIT_OVERLAP
    }
}
