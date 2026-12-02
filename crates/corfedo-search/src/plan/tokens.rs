//! Lookups in a shard's token postings: a term's evidence per file, the files for which a text
//! node is true, and the statistics `N` and `df` of a repository's build.
//!
//! A term's content and declared-name forms match as written when the term is case-sensitive
//! ([`Term::case_sensitive`]) and ASCII case-insensitively otherwise; its path and file-name
//! forms always match ASCII case-insensitively. A form matches the keys that start with it, so
//! the lists of those keys hold the files whose field has the form at a token start, and a
//! content count is the number of those token starts. A term's forms are distinct and none is a
//! prefix of another, so each key matches at most one of them and each token start counts once.
//!
//! A lookup scans the key range of each path form once. The lowercase of every content form
//! starts with exactly one path form, so the keys a content form matches lie in that path
//! form's range, and the scan reads their content and declared lists there.
//!
//! Work units: one per key a scan reads ([`corfedo_shard::TokenPrefixed::scanned`]) and one per
//! posting or bitmap word of every list read, also when a lookup finds nothing; the statistics
//! add, per term and shard, the bytes of a bitmap over the shard's files and one unit per word
//! of it counted. Each read is reserved before it, at most the keys it can read, and the keys it
//! did not read are refunded. A lookup is `None` when the meter stops it, also one that reads
//! nothing: it asks the meter first.
use super::postings::decode_cost;
use corfedo_model::WorkMeter;
use corfedo_query::analysis::Term;
use corfedo_shard::{TokenField, TokenList, TokenPostings};

/// The content and declared-name fields, as a mask.
const WRITTEN: u8 = TokenField::Content as u8 | TokenField::Declared as u8;

/// The fields a lookup reads. Each set has a path field, whose lists need every path form's
/// range read: a set of content fields alone would read keys outside the content forms' ranges
/// and charge them.
#[derive(Clone, Copy)]
enum Fields {
    /// Every field.
    All,
    /// The fields of the statistics' `df`: content and path.
    Frequency,
}

impl Fields {
    fn mask(self) -> u8 {
        match self {
            Self::All => 0xf,
            Self::Frequency => TokenField::Content as u8 | TokenField::Path as u8,
        }
    }
}

/// A term's forms for token-postings lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermForms {
    content: Vec<String>,
    path: Vec<String>,
    case: bool,
    /// For a case-sensitive term, per path form the indices of the content forms whose
    /// lowercase starts with it; empty otherwise. Each content form is in one group: its
    /// lowercase is the lowercase of a cut part, which a path form starts, and two path forms
    /// that both started it would start each other.
    groups: Vec<Vec<usize>>,
}

impl TermForms {
    pub fn new(term: &Term) -> Self {
        let (content, path, case) = (
            term.content_forms(),
            term.path_forms(),
            term.case_sensitive(),
        );
        let groups = if case {
            path.iter()
                .map(|p| {
                    (0..content.len())
                        .filter(|&c| content[c].to_ascii_lowercase().starts_with(p.as_str()))
                        .collect()
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            content,
            path,
            case,
            groups,
        }
    }

    /// The forms matched in content and declared names ([`Term::content_forms`]).
    pub fn content(&self) -> &[String] {
        &self.content
    }

    /// The forms matched in paths and file names ([`Term::path_forms`]).
    pub fn path(&self) -> &[String] {
        &self.path
    }

    /// Whether content and declared names match the content forms as written.
    pub fn case_sensitive(&self) -> bool {
        self.case
    }

    /// Whether `key`, a key in the range of path form `form`, holds the term's content and
    /// declared evidence: always for a case-insensitive term, whose content forms are its path
    /// forms, and otherwise when it starts with a content form of the form's group as written.
    fn written(&self, form: usize, key: &[u8]) -> bool {
        !self.case
            || self.groups[form]
                .iter()
                .any(|&c| key.starts_with(self.content[c].as_bytes()))
    }
}

/// A term's evidence in one file from token postings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenEvidence {
    /// The token starts of the content where a content form begins.
    pub count: u32,
    /// A declared name has a content form at a token start.
    pub declared: bool,
    /// The path has a path form at a token start.
    pub path: bool,
    /// The file name before its first `.` has a path form at a token start.
    pub file: bool,
}

impl TokenEvidence {
    /// Whether the term has evidence in the file: a content count above zero, or declared,
    /// path or file evidence.
    pub fn any(self) -> bool {
        self.count > 0 || self.declared || self.path || self.file
    }

    /// Adds a posting of `field` with the content count `count`, zero for the other fields.
    pub(crate) fn add(&mut self, field: TokenField, count: u32) {
        match field {
            TokenField::Content => self.count = self.count.saturating_add(count),
            TokenField::Declared => self.declared = true,
            TokenField::Path => self.path = true,
            TokenField::File => self.file = true,
        }
    }
}

/// Calls `list` for each list of the fields in `fields` of the keys the term's forms match,
/// charging the keys scanned and the lists read; `None` when the work stopped.
fn each_list<'a>(
    postings: TokenPostings<'a>,
    term: &TermForms,
    fields: Fields,
    meter: &mut WorkMeter,
    mut list: impl FnMut(TokenField, TokenList<'a>),
) -> Option<()> {
    let fields = fields.mask();
    for (f, form) in term.path.iter().enumerate() {
        let form = form.as_bytes();
        let bound = postings.search_bound();
        if bound > 0 && !meter.spend(bound) {
            return None;
        }
        let mut keys = postings.prefixed(form);
        meter.refund(bound - keys.scanned());
        loop {
            let bound = keys.next_bound();
            if bound == 0 {
                break;
            }
            if !meter.spend(bound) {
                return None;
            }
            let before = keys.scanned();
            let entry = keys.next();
            meter.refund(bound - (keys.scanned() - before));
            let Some(entry) = entry else {
                break;
            };
            let mask = if term.written(f, entry.key.as_bytes()) {
                fields
            } else {
                fields & !WRITTEN
            };
            for field in TokenField::ALL {
                if mask & field.bit() == 0 {
                    continue;
                }
                if let Some(files) = entry.list(field) {
                    if !meter.spend(decode_cost(files.files)) {
                        return None;
                    }
                    list(field, files);
                }
            }
        }
    }
    Some(())
}

/// Calls `posting` with each posting of the term's evidence in a shard: the file, the field
/// and, for content, the file's count; a file's [`TokenEvidence`] is the [`TokenEvidence::add`]
/// of its postings. `None` when the work stopped.
pub(crate) fn each_evidence(
    postings: TokenPostings<'_>,
    term: &TermForms,
    meter: &mut WorkMeter,
    mut posting: impl FnMut(u32, TokenField, u32),
) -> Option<()> {
    if !meter.spend(0) {
        return None;
    }
    each_list(postings, term, Fields::All, meter, |field, list| {
        // Content lists carry one count per file; the others none.
        let mut counts = list.counts();
        for file in list.files.iter() {
            posting(file, field, counts.next().unwrap_or(0));
        }
    })
}

/// A term's evidence per file of a shard: the files with evidence ([`TokenEvidence::any`]) in
/// ordinal order; `None` when the work stopped.
pub fn file_evidence(
    postings: TokenPostings<'_>,
    term: &TermForms,
    meter: &mut WorkMeter,
) -> Option<Vec<(u32, TokenEvidence)>> {
    let mut evidence = vec![TokenEvidence::default(); postings.universe() as usize];
    let mut touched: Vec<u32> = vec![];
    each_evidence(postings, term, meter, |file, field, count| {
        let Some(e) = evidence.get_mut(file as usize) else {
            return;
        };
        if !e.any() {
            touched.push(file);
        }
        e.add(field, count);
    })?;
    touched.sort_unstable();
    touched.dedup();
    Some(
        touched
            .into_iter()
            .map(|file| (file, evidence[file as usize]))
            .filter(|(_, e)| e.any())
            .collect(),
    )
}

/// Ordinal flags over a shard's files.
struct Marked(Vec<u64>);
impl Marked {
    fn new(universe: u32) -> Self {
        Self(vec![0; (universe as usize).div_ceil(64)])
    }

    fn mark(&mut self, list: TokenList<'_>) {
        for file in list.files.iter() {
            if let Some(word) = self.0.get_mut(file as usize / 64) {
                *word |= 1 << (file % 64);
            }
        }
    }

    fn count(&self) -> u64 {
        self.0.iter().map(|w| u64::from(w.count_ones())).sum()
    }

    fn files(&self) -> Vec<u32> {
        let mut files = Vec::with_capacity(self.count() as usize);
        for (w, mut bits) in self.0.iter().copied().enumerate() {
            while bits != 0 {
                files.push(w as u32 * 64 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
        files
    }
}

/// The files of a shard for which a text node with `terms` is true, in ordinal order: those in
/// which a term has evidence ([`TokenEvidence::any`]); `None` when the work stopped.
pub fn text_node_files(
    postings: TokenPostings<'_>,
    terms: &[TermForms],
    meter: &mut WorkMeter,
) -> Option<Vec<u32>> {
    Some(Marked(text_node_words(postings, terms, meter)?).files())
}

/// The files of [`text_node_files`] as bitmap words: file `f` is bit `f % 64` of word `f / 64`,
/// in `universe.div_ceil(64)` words; `None` when the work stopped. The caller reserves the
/// bitmap's bytes, `universe.div_ceil(64) × 8`, before the call: the lookup charges only the
/// keys and lists it reads.
pub(crate) fn text_node_words(
    postings: TokenPostings<'_>,
    terms: &[TermForms],
    meter: &mut WorkMeter,
) -> Option<Vec<u64>> {
    if !meter.spend(0) {
        return None;
    }
    let mut marked = Marked::new(postings.universe());
    for term in terms {
        each_list(postings, term, Fields::All, meter, |_, list| {
            marked.mark(list)
        })?;
    }
    Some(marked.0)
}

/// The statistics of a repository's build for its ranking terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statistics {
    /// `N`: the files of the build over all its shards.
    pub files: u64,
    /// Per term, `df`: the files with a content count above zero or path evidence.
    pub df: Vec<u64>,
}

/// The statistics of the build whose shards' token postings are `shards`, every shard of the
/// build, for `terms`; `None` when the work stopped.
pub fn statistics<'a>(
    shards: impl IntoIterator<Item = TokenPostings<'a>>,
    terms: &[TermForms],
    meter: &mut WorkMeter,
) -> Option<Statistics> {
    if !meter.spend(0) {
        return None;
    }
    let mut statistics = Statistics {
        files: 0,
        df: vec![0; terms.len()],
    };
    for postings in shards {
        statistics.files += u64::from(postings.universe());
        let words = u64::from(postings.universe()).div_ceil(64);
        for (term, df) in terms.iter().zip(&mut statistics.df) {
            // The bitmap's bytes before it is allocated, one unit per word before it is counted.
            if !meter.spend(words * 8) {
                return None;
            }
            let mut marked = Marked::new(postings.universe());
            each_list(postings, term, Fields::Frequency, meter, |_, list| {
                marked.mark(list)
            })?;
            if !meter.spend(words) {
                return None;
            }
            *df += marked.count();
        }
    }
    Some(statistics)
}
