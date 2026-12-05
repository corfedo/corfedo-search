//! ASCII case-insensitive substring search for prepared literal matchers.
//!
//! The two rarest needle positions (every position of a 3-byte needle) are compared
//! at each start position after setting bit 5 on letter positions, which equates
//! exactly the two ASCII cases of a letter; candidates are verified with
//! `eq_ignore_ascii_case`. Each step compares 64 start positions: with NEON on
//! aarch64 and with AVX2 on x86_64 CPUs that support it (selected at runtime;
//! AVX-512BW measured no faster). Other targets use the scalar comparison.

/// ASCII-folded byte frequency ranks over Linux, dotnet/runtime and llvm-project
/// source (0 = rarest).
const BYTE_RANKS: [u8; 256] = [
    55, 41, 32, 34, 29, 24, 25, 36, 28, 218, 233, 33, 47, 152, 17, 0, 30, 18, 1, 19, 26, 39, 22,
    20, 23, 2, 27, 53, 38, 35, 31, 21, 255, 171, 184, 179, 166, 187, 172, 164, 203, 202, 186, 170,
    225, 215, 205, 200, 226, 214, 206, 201, 197, 182, 194, 177, 185, 178, 209, 204, 183, 193, 190,
    161, 169, 247, 210, 239, 231, 253, 223, 212, 207, 245, 167, 198, 237, 229, 241, 235, 227, 173,
    243, 249, 251, 219, 216, 188, 221, 191, 175, 196, 162, 195, 159, 234, 165, 248, 211, 240, 232,
    254, 224, 213, 208, 246, 168, 199, 238, 230, 242, 236, 228, 174, 244, 250, 252, 220, 217, 189,
    222, 192, 176, 181, 163, 180, 160, 40, 156, 144, 151, 141, 146, 118, 138, 104, 132, 125, 93,
    116, 145, 114, 96, 121, 142, 97, 117, 80, 135, 115, 101, 91, 108, 102, 137, 99, 140, 109, 105,
    112, 134, 126, 82, 84, 113, 103, 90, 94, 133, 88, 87, 83, 81, 106, 127, 130, 124, 85, 78, 92,
    110, 86, 95, 98, 148, 111, 122, 136, 147, 129, 100, 119, 3, 4, 72, 128, 69, 66, 49, 44, 42, 45,
    46, 48, 63, 56, 65, 75, 123, 79, 51, 50, 37, 43, 57, 59, 70, 73, 61, 64, 58, 62, 52, 60, 77,
    120, 155, 150, 153, 158, 157, 154, 149, 139, 76, 89, 107, 74, 5, 131, 143, 68, 67, 71, 54, 6,
    7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// One compared needle position.
#[derive(Debug, Clone, Copy)]
struct Probe {
    offset: usize,
    /// Needle byte with `mask` applied.
    byte: u8,
    /// `0x20` for letters, otherwise `0`.
    mask: u8,
}

impl Probe {
    fn new(needle: &[u8], offset: usize) -> Self {
        let mask = if needle[offset].is_ascii_alphabetic() {
            0x20
        } else {
            0
        };
        Self {
            offset,
            byte: needle[offset] | mask,
            mask,
        }
    }

    #[inline]
    fn matches(self, haystack: &[u8], start: usize) -> bool {
        haystack[start + self.offset] | self.mask == self.byte
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AsciiSubstring {
    needle: Box<[u8]>,
    /// The second and third probes are equal unless the needle has exactly three bytes.
    probes: [Probe; 3],
    /// The CPU supports AVX2.
    #[cfg(target_arch = "x86_64")]
    avx2: bool,
}

impl AsciiSubstring {
    pub(crate) fn new(needle: &[u8]) -> Self {
        let probes = if needle.is_empty() {
            [Probe {
                offset: 0,
                byte: 0,
                mask: 0,
            }; 3]
        } else {
            let rank = |o: &usize| BYTE_RANKS[usize::from(needle[*o].to_ascii_lowercase())];
            let first = (0..needle.len()).min_by_key(rank).expect("needle");
            let second = (0..needle.len())
                .filter(|o| *o != first)
                .min_by_key(rank)
                .unwrap_or(first);
            let third = if needle.len() == 3 {
                3 - first - second
            } else {
                second
            };
            [first, second, third].map(|o| Probe::new(needle, o))
        };
        Self {
            #[cfg(target_arch = "x86_64")]
            avx2: std::arch::is_x86_feature_detected!("avx2"),
            needle: needle.into(),
            probes,
        }
    }

    /// This matcher with the AVX2 kernel when the CPU supports it, and with the scalar
    /// fallback.
    #[cfg(all(test, target_arch = "x86_64"))]
    #[allow(
        dead_code,
        reason = "called by tests/ascii_substring.rs, which compiles this file as its own module"
    )]
    pub(crate) fn x86_variants(&self) -> Vec<Self> {
        let mut variants = vec![Self {
            avx2: false,
            ..self.clone()
        }];
        variants.extend(self.avx2.then(|| self.clone()));
        variants
    }

    pub(crate) fn memory_usage(&self) -> usize {
        Self::memory_of(self.needle.len())
    }

    /// The memory of a searcher of a needle of `len` bytes, before it is built.
    pub(crate) fn memory_of(len: usize) -> usize {
        std::mem::size_of::<Self>() + len
    }

    pub(crate) fn find(&self, bytes: &[u8]) -> Option<(usize, usize)> {
        self.find_at(bytes, 0).map(|s| (s, s + self.needle.len()))
    }

    /// Leftmost non-overlapping matches.
    pub(crate) fn iter<'a>(&'a self, bytes: &'a [u8]) -> Matches<'a> {
        Matches {
            searcher: self,
            bytes,
            at: 0,
        }
    }

    /// Leftmost match starting at or after `from`.
    pub(crate) fn find_at(&self, haystack: &[u8], from: usize) -> Option<usize> {
        let n = self.needle.len();
        if haystack.len() < n || from > haystack.len() - n {
            return None;
        }
        if n == 0 {
            return Some(from);
        }
        let last = haystack.len() - n;
        #[cfg(target_arch = "aarch64")]
        // SAFETY: NEON is a baseline feature of every aarch64 Rust target.
        return unsafe {
            if n == 3 {
                self.neon::<true>(haystack, from, last)
            } else {
                self.neon::<false>(haystack, from, last)
            }
        };

        #[cfg(target_arch = "x86_64")]
        if self.avx2 {
            // SAFETY: construction detected AVX2 on the running CPU.
            return unsafe {
                if n == 3 {
                    self.avx2::<true>(haystack, from, last)
                } else {
                    self.avx2::<false>(haystack, from, last)
                }
            };
        }

        #[cfg(not(target_arch = "aarch64"))]
        self.scalar(haystack, from, last)
    }

    #[inline]
    fn verify(&self, haystack: &[u8], start: usize) -> bool {
        haystack[start..start + self.needle.len()].eq_ignore_ascii_case(&self.needle)
    }

    /// Reference comparison for start positions `from..=last`.
    pub(crate) fn scalar(&self, haystack: &[u8], from: usize, last: usize) -> Option<usize> {
        let [a, b, c] = self.probes;
        (from..=last).find(|&s| {
            a.matches(haystack, s)
                && b.matches(haystack, s)
                && c.matches(haystack, s)
                && self.verify(haystack, s)
        })
    }

    /// Start positions `from..=last`, where `last + needle.len() == haystack.len()`.
    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "neon")]
    fn neon<const TRIPLE: bool>(
        &self,
        haystack: &[u8],
        mut p: usize,
        last: usize,
    ) -> Option<usize> {
        use std::arch::aarch64::*;
        let ptr = haystack.as_ptr();
        let [a, b, c] = self.probes;
        let splat = |probe: Probe| (vdupq_n_u8(probe.byte), vdupq_n_u8(probe.mask));
        let ((va, ka), (vb, kb), (vc, kc)) = (splat(a), splat(b), splat(c));
        let block = |at: usize| {
            // SAFETY: callers ensure at + 15 <= last and every probe offset is below
            // needle.len(), so each 16-byte load ends at or before
            // last + needle.len() == haystack.len().
            let (x, y) = unsafe {
                (
                    vld1q_u8(ptr.add(at + a.offset)),
                    vld1q_u8(ptr.add(at + b.offset)),
                )
            };
            let eq = vandq_u8(vceqq_u8(vorrq_u8(x, ka), va), vceqq_u8(vorrq_u8(y, kb), vb));
            if TRIPLE {
                // SAFETY: as above.
                let z = unsafe { vld1q_u8(ptr.add(at + c.offset)) };
                vandq_u8(eq, vceqq_u8(vorrq_u8(z, kc), vc))
            } else {
                eq
            }
        };
        // Four mask bits per lane, lowest lane first.
        let lanes = |eq: uint8x16_t| {
            vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                eq,
            ))))
        };
        let candidates = |base: usize, mut mask: u64| {
            while mask != 0 {
                let lane = (mask.trailing_zeros() / 4) as usize;
                if self.verify(haystack, base + lane) {
                    return Some(base + lane);
                }
                mask &= !(0xf << (lane * 4));
            }
            None
        };
        while p + 64 <= last + 1 {
            let e = [block(p), block(p + 16), block(p + 32), block(p + 48)];
            if vmaxvq_u8(vorrq_u8(vorrq_u8(e[0], e[1]), vorrq_u8(e[2], e[3]))) != 0 {
                for (j, eq) in e.into_iter().enumerate() {
                    if let Some(found) = candidates(p + j * 16, lanes(eq)) {
                        return Some(found);
                    }
                }
            }
            p += 64;
        }
        while p + 16 <= last + 1 {
            let eq = block(p);
            if vmaxvq_u8(eq) != 0
                && let Some(found) = candidates(p, lanes(eq))
            {
                return Some(found);
            }
            p += 16;
        }
        self.scalar(haystack, p, last)
    }

    /// Start positions `from..=last`, where `last + needle.len() == haystack.len()`.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn avx2<const TRIPLE: bool>(
        &self,
        haystack: &[u8],
        mut p: usize,
        last: usize,
    ) -> Option<usize> {
        use std::arch::x86_64::*;
        let ptr = haystack.as_ptr();
        let [a, b, c] = self.probes;
        let splat = |probe: Probe| {
            (
                _mm256_set1_epi8(probe.byte as i8),
                _mm256_set1_epi8(probe.mask as i8),
            )
        };
        let ((va, ka), (vb, kb), (vc, kc)) = (splat(a), splat(b), splat(c));
        let block = |at: usize| {
            // SAFETY: callers ensure at + 31 <= last and every probe offset is below
            // needle.len(), so each 32-byte load ends at or before
            // last + needle.len() == haystack.len().
            let (x, y) = unsafe {
                (
                    _mm256_loadu_si256(ptr.add(at + a.offset).cast()),
                    _mm256_loadu_si256(ptr.add(at + b.offset).cast()),
                )
            };
            let eq = _mm256_and_si256(
                _mm256_cmpeq_epi8(_mm256_or_si256(x, ka), va),
                _mm256_cmpeq_epi8(_mm256_or_si256(y, kb), vb),
            );
            if TRIPLE {
                // SAFETY: as above.
                let z = unsafe { _mm256_loadu_si256(ptr.add(at + c.offset).cast()) };
                _mm256_and_si256(eq, _mm256_cmpeq_epi8(_mm256_or_si256(z, kc), vc))
            } else {
                eq
            }
        };
        let candidates = |base: usize, mut mask: u64| {
            while mask != 0 {
                let lane = mask.trailing_zeros() as usize;
                if self.verify(haystack, base + lane) {
                    return Some(base + lane);
                }
                mask &= mask - 1;
            }
            None
        };
        while p + 64 <= last + 1 {
            let (lo, hi) = (block(p), block(p + 32));
            let mask = u64::from(_mm256_movemask_epi8(lo) as u32)
                | u64::from(_mm256_movemask_epi8(hi) as u32) << 32;
            if mask != 0
                && let Some(found) = candidates(p, mask)
            {
                return Some(found);
            }
            p += 64;
        }
        while p + 32 <= last + 1 {
            let mask = u64::from(_mm256_movemask_epi8(block(p)) as u32);
            if mask != 0
                && let Some(found) = candidates(p, mask)
            {
                return Some(found);
            }
            p += 32;
        }
        self.scalar(haystack, p, last)
    }
}

pub(crate) struct Matches<'a> {
    searcher: &'a AsciiSubstring,
    bytes: &'a [u8],
    at: usize,
}

impl Iterator for Matches<'_> {
    type Item = (usize, usize);
    fn next(&mut self) -> Option<Self::Item> {
        let start = self.searcher.find_at(self.bytes, self.at)?;
        let end = start + self.searcher.needle.len();
        self.at = end.max(start + 1);
        Some((start, end))
    }
}
