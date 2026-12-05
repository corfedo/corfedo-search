//! Prepared byte literals with cancellable windows and greedy occurrence cursors.
use super::ascii::{AsciiSubstring, Matches};
use corfedo_model::WorkMeter;
const WINDOW: usize = 64 * 1024;
#[derive(Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "memchr's x86_64 memmem searcher state is large; boxing it adds an indirection or allocation on the scan path"
)]
enum Kernel {
    Sensitive(memchr::memmem::Finder<'static>),
    Insensitive(AsciiSubstring),
}

#[derive(Debug, Clone)]
pub(crate) struct LiteralMatcher {
    kernel: Kernel,
    len: usize,
}

impl LiteralMatcher {
    /// Case-insensitive needles without ASCII letters use the case-sensitive kernel.
    pub(crate) fn exact_kernel(needle: &str, sensitive: bool) -> bool {
        sensitive || !needle.bytes().any(|b| b.is_ascii_alphabetic())
    }

    pub(crate) fn new_sensitive(needle: &str, sensitive: bool) -> Self {
        let kernel = if Self::exact_kernel(needle, sensitive) {
            Kernel::Sensitive(memchr::memmem::Finder::new(needle.as_bytes()).into_owned())
        } else {
            Kernel::Insensitive(AsciiSubstring::new(needle.as_bytes()))
        };
        Self {
            kernel,
            len: needle.len(),
        }
    }

    /// The start of the first match at or after `from` that ends within `text`, every start
    /// tried, so matches may overlap. It charges nothing: the caller charges the bytes it
    /// searches.
    pub(crate) fn find_at(&self, text: &[u8], from: usize) -> Option<usize> {
        match &self.kernel {
            Kernel::Sensitive(f) => text.get(from..).and_then(|t| f.find(t)).map(|s| from + s),
            Kernel::Insensitive(f) => f.find_at(text, from),
        }
    }

    pub(crate) fn memory_usage(&self) -> usize {
        match &self.kernel {
            Kernel::Sensitive(f) => f.needle().len(),
            Kernel::Insensitive(f) => f.memory_usage(),
        }
    }

    /// The first match at or after `from`. Each window is charged in full before it is
    /// searched.
    pub(crate) fn find_from(
        &self,
        text: &[u8],
        from: usize,
        meter: &mut WorkMeter,
    ) -> Option<Option<(usize, usize)>> {
        let found = self.search(text, from, meter)?;
        meter.spend(0).then_some(found.map(|(range, _)| range))
    }

    /// The first match at or after `from`, charged for the bytes scanned up to its end: the
    /// window holding the match is charged from its start to the match end. Windows before it,
    /// and every window of a search without a match, are charged in full as by
    /// [`Self::find_from`].
    pub(crate) fn probe_from(
        &self,
        text: &[u8],
        from: usize,
        meter: &mut WorkMeter,
    ) -> Option<Option<(usize, usize)>> {
        let found = self.search(text, from, meter)?;
        if let Some((_, unscanned)) = found {
            meter.refund(unscanned as u64);
        }
        meter.spend(0).then_some(found.map(|(range, _)| range))
    }

    /// Searches window by window, charging each window before searching it: the first match
    /// and the bytes of its window after the match end.
    fn search(
        &self,
        text: &[u8],
        from: usize,
        meter: &mut WorkMeter,
    ) -> Option<Option<((usize, usize), usize)>> {
        let overlap = self.len.saturating_sub(1);
        let mut start = from;
        loop {
            let end = text.len().min(start.saturating_add(WINDOW + overlap));
            if !meter.spend((end - start) as u64) {
                return None;
            }

            #[cfg(feature = "allocation-profile")]
            crate::measurements::submitted(end - start);
            let found = match &self.kernel {
                Kernel::Sensitive(f) => f.find(&text[start..end]).map(|s| (s, s + self.len)),
                Kernel::Insensitive(f) => f.find(&text[start..end]),
            };
            if let Some((s, e)) = found {
                return Some(Some(((start + s, start + e), end - start - e)));
            }
            if end == text.len() {
                return Some(None);
            }
            start += WINDOW;
        }
    }

    pub(crate) fn occurrences_from<'a>(
        &'a self,
        text: &'a [u8],
        from: usize,
    ) -> LiteralOccurrences<'a> {
        LiteralOccurrences {
            matcher: self,
            text,
            start: from,
            boundary: from,
            last_end: from,
            end: from,
            read: from,
            iter: None,
            done: false,
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "memchr's x86_64 memmem searcher state is large; boxing it adds an indirection or allocation on the scan path"
)]
enum WindowMatches<'a> {
    Sensitive(memchr::memmem::FindIter<'a, 'a>, usize),
    Insensitive(Matches<'a>),
}

impl Iterator for WindowMatches<'_> {
    type Item = (usize, usize);
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Sensitive(i, len) => i.next().map(|s| (s, s + *len)),
            Self::Insensitive(i) => i.next(),
        }
    }
}

/// A literal's greedy occurrences, searched window by window. Each window is charged in full
/// when its search starts; [`Self::settle`] refunds the bytes of the window being searched
/// after the last occurrence it gave.
pub(crate) struct LiteralOccurrences<'a> {
    matcher: &'a LiteralMatcher,
    text: &'a [u8],
    start: usize,
    boundary: usize,
    last_end: usize,
    /// The end of the window being searched, charged up to there.
    end: usize,
    /// The end of the last occurrence the window being searched gave, or its start.
    read: usize,
    iter: Option<WindowMatches<'a>>,
    done: bool,
}

impl LiteralOccurrences<'_> {
    /// Refunds the charged bytes that the search has not read: those of the window being
    /// searched after the last occurrence it gave. A finished search read its windows whole.
    pub(crate) fn settle(self, meter: &mut WorkMeter) {
        if self.iter.is_some() {
            meter.refund((self.end - self.read) as u64);
        }
    }

    pub(crate) fn next(&mut self, meter: &mut WorkMeter) -> Option<Option<(usize, usize)>> {
        loop {
            if self.done {
                return Some(None);
            }
            if self.iter.is_none() {
                self.boundary = self.text.len().min(self.start.saturating_add(WINDOW));
                let end = self.text.len().min(
                    self.boundary
                        .saturating_add(self.matcher.len.saturating_sub(1)),
                );
                if !meter.spend((end - self.start) as u64) {
                    return None;
                }

                #[cfg(feature = "allocation-profile")]
                crate::measurements::submitted(end - self.start);
                (self.end, self.read) = (end, self.start);
                self.iter = Some(match &self.matcher.kernel {
                    Kernel::Sensitive(f) => WindowMatches::Sensitive(
                        f.find_iter(&self.text[self.start..end]),
                        self.matcher.len,
                    ),
                    Kernel::Insensitive(f) => {
                        WindowMatches::Insensitive(f.iter(&self.text[self.start..end]))
                    }
                });
            }
            if !meter.spend(1) {
                return None;
            }
            if let Some((s, e)) = self.iter.as_mut().expect("window").next() {
                let range = (self.start + s, self.start + e);
                if range.0 < self.boundary || self.boundary == self.text.len() {
                    self.last_end = range.1.max(range.0 + usize::from(s == e));
                    self.read = range.1;
                    return meter.spend(0).then_some(Some(range));
                }
            } else if self.boundary == self.text.len() {
                self.done = true;
                self.iter = None;
                return Some(None);
            }
            self.start = self.boundary.max(self.last_end);
            self.iter = None;
        }
    }
}
