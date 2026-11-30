//! Analysis of a text node into terms, its module text and its trait preference.
//!
//! The text is read word by word, a word being a run of non-whitespace characters. A word that
//! holds an apostrophe (`'` or `’`) and does not start with one is first cut: a trailing `n't`
//! goes with its `n` (`isn't` gives `is`), any other word is cut at its first apostrophe (`etcd's`
//! gives `etcd`), and a word the cut leaves empty is dropped. Each word is then cleaned and gets
//! one role:
//!
//! - A word with `(` whose text before the first `(` (after leading quotes and brackets) is an
//!   identifier or a qualified name is reduced to that name and is a symbol.
//! - Otherwise surrounding quotes, backticks, brackets and sentence punctuation are removed and a
//!   trailing `()` is noted, only when the rest is a plain word, an identifier, `Q.S`/`Q::S` or a
//!   path; any other word is kept unchanged.
//! - Filler: all its code tokens are filler words (a word without code tokens is filler), or
//!   `search` used as the verb (before `for`, or first and before a filler word).
//! - Request: all its tokens are request words such as `implementation` or `defined`, unquoted and
//!   not called. Request words weigh less and take no part in the module text; a node with no
//!   other word keeps them as its topic.
//! - Symbol: code shape, or a quoted or called identifier. A node's only kept word is a symbol
//!   when code-shaped, quoted, called or `Q.S`, else context.
//! - Context: every other word.
//!
//! Symbol words give symbol terms: `Q.S` and `Q::S` give `S` and then each qualifier part. Context
//! and request words give word terms: their lowercased parts of at least three characters (context
//! parts outside a stop list), each with its stem as a variant. Terms are distinct by text and
//! kind, in the order of their first occurrence, each with its greatest role. A term none of whose forms (text and variants) has a part, a maximal
//! run of `[A-Za-z0-9_]` of at least three bytes, is dropped.

/// Terms over all text nodes and identifier phrases of a query.
pub const MAX_TERMS: usize = 128;
/// Bytes of term texts and variants over all text nodes and identifier phrases of a query.
pub const MAX_TERM_BYTES: usize = 4096;
/// Variants of one term.
pub const MAX_VARIANTS: usize = 8;
/// Bytes of a form; a longer part is cut to it.
pub const MAX_FORM_BYTES: usize = 32;

/// The shortest part of a form that matches.
const MIN_PART_BYTES: usize = 3;
/// The shortest lowercased part of a context or request word that gives a term, in characters.
const MIN_WORD_TERM_CHARS: usize = 3;
/// Code tokens of this many UTF-8 bytes or more are dropped.
const MAX_TOKEN_BYTES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TermKind {
    /// Case-insensitive; matches its text and variants.
    Word,
    /// An identifier: case-sensitive with an uppercase letter; a declaration of the exact name
    /// is a definition.
    Symbol,
}

/// The weight class of a term; `Topic` weighs more than `Request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TermRole {
    /// What the user wants done with the topic.
    Request,
    /// What the query is about.
    Topic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub text: String,
    pub kind: TermKind,
    pub role: TermRole,
    /// Further forms: a word's stem when it differs from the text.
    pub variants: Vec<String>,
}

impl Term {
    /// The text and the variants.
    pub(crate) fn forms(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.text.as_str()).chain(self.variants.iter().map(String::as_str))
    }

    /// Bytes of the text and the variants.
    pub(crate) fn bytes(&self) -> usize {
        self.forms().map(str::len).sum()
    }

    /// The parts of the text and then of each variant: their maximal runs of `[A-Za-z0-9_]` of at
    /// least three bytes.
    pub fn parts(&self) -> impl Iterator<Item = &str> {
        self.forms().flat_map(parts)
    }

    /// The forms matched in content and declared names: the parts cut at [`MAX_FORM_BYTES`], as
    /// written for a symbol with an ASCII uppercase letter and lowercase otherwise, distinct and
    /// without those another form is a prefix of.
    pub fn content_forms(&self) -> Vec<String> {
        self.cut_forms(self.case_sensitive())
    }

    /// Whether content and declared names match the term as written: a symbol with an ASCII
    /// uppercase letter. Every other term, and every term in paths and file names, matches
    /// ASCII case-insensitively.
    pub fn case_sensitive(&self) -> bool {
        self.kind == TermKind::Symbol && self.text.bytes().any(|b| b.is_ascii_uppercase())
    }

    /// The forms matched in paths and file names: the lowercase parts cut at
    /// [`MAX_FORM_BYTES`], distinct and without those another form is a prefix of.
    pub fn path_forms(&self) -> Vec<String> {
        self.cut_forms(false)
    }

    fn cut_forms(&self, written: bool) -> Vec<String> {
        let forms: Vec<String> = self
            .parts()
            .map(|p| {
                let cut = &p[..p.len().min(MAX_FORM_BYTES)];
                if written {
                    cut.to_owned()
                } else {
                    cut.to_ascii_lowercase()
                }
            })
            .collect();
        // A match of a longer form at a token start is one of its prefix.
        forms
            .iter()
            .enumerate()
            .filter(|&(i, form)| {
                !forms.iter().enumerate().any(|(j, other)| {
                    j != i && form.starts_with(other.as_str()) && (other != form || j < i)
                })
            })
            .map(|(_, form)| form.clone())
            .collect()
    }
}

/// Preferences of a query that lift trait demotions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TraitPreference {
    /// `tests` or `testing` anywhere, or `test` as the last word.
    pub tests: bool,
    /// `generated`, `migration` or `migrations`.
    pub generated: bool,
}

impl TraitPreference {
    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            tests: self.tests || other.tests,
            generated: self.generated || other.generated,
        }
    }
}

/// The analysis of one text node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Analysis {
    pub terms: Vec<Term>,
    /// The tokens that are not filler of the kept words, as written, separated by single spaces.
    pub module_text: String,
    pub preference: TraitPreference,
    /// The kept words that put at least one token into the module text.
    pub(crate) module_words: usize,
}

/// The parts of a form: its maximal runs of `[A-Za-z0-9_]` of at least three bytes.
fn parts(form: &str) -> impl Iterator<Item = &str> {
    form.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|p| p.len() >= MIN_PART_BYTES)
}

/// The symbol terms of an identifier phrase: those a symbol word of `text` gives. Empty when
/// `text` is not one identifier or qualified name.
pub(crate) fn phrase_terms(text: &str) -> Vec<Term> {
    let mut terms = Terms::default();
    if is_identifier(text) || is_qualified(text) {
        terms.add_symbol(text);
    }
    terms.finish()
}

const FILLER_WORDS: &[&str] = &[
    "how",
    "where",
    "what",
    "which",
    "when",
    "why",
    "who",
    "find",
    "show",
    "tell",
    "explain",
    "locate",
    "does",
    "the",
    "this",
    "that",
    "these",
    "those",
    "there",
    "here",
    "please",
    "me",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "do",
    "did",
    "can",
    "could",
    "would",
    "should",
    "will",
    "need",
    "needs",
    "want",
    "trying",
    "understand",
    "know",
    "happens",
    "i",
    "im",
    "my",
    "we",
    "our",
    "us",
    "you",
    "your",
    "m",
    "ve",
    "ll",
    "re",
    "d",
    "a",
    "an",
    "of",
    "in",
    "on",
    "at",
    "to",
    "for",
    "from",
    "with",
    "by",
    "and",
    "or",
    "it",
    "its",
    "about",
    "into",
    "so",
    "if",
    "then",
    "than",
];
const STOP_WORDS: &[&str] = &[
    "the", "a", "an", "in", "of", "for", "to", "and", "or", "on", "with", "by", "from", "how",
    "where", "is", "are", "what", "which", "when", "does", "do", "it", "its", "that", "this",
    "into", "at", "as", "be", "not", "no", "find", "show", "code",
];
const REQUEST_WORDS: &[&str] = &[
    "implementation",
    "implement",
    "handled",
    "handle",
    "handling",
    "logic",
    "code",
    "defined",
    "declared",
    "implemented",
    "specified",
    "located",
];
const GENERATED_WORDS: &[&str] = &["generated", "migration", "migrations"];
const LEAD: &[char] = &['`', '"', '\'', '(', '[', '{', '<'];
const TRAIL_PUNCTUATION: &[char] = &['`', '"', '\'', '.', ',', ';', ':', '?', '!'];
const TRAIL: &[char] = &[
    '`', '"', '\'', ')', ']', '}', '>', '.', ',', ';', ':', '?', '!',
];
const PART_SEPARATORS: &[char] = &['/', '-', '_', '.'];
/// The first matching suffix whose replacement leaves at least four UTF-16 units is replaced.
const SUFFIXES: &[(&str, &str)] = &[
    ("ications", "ic"),
    ("ication", "ic"),
    ("ations", ""),
    ("ation", ""),
    ("ies", "y"),
    ("ing", ""),
    ("ers", ""),
    ("er", ""),
    ("es", ""),
    ("s", ""),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Filler,
    Symbol,
    Context,
    Request,
}

struct Cleaned<'a> {
    text: &'a str,
    quoted: bool,
    call: bool,
    /// A word with `(` reduced to the name before it.
    reduced: bool,
}

/// A code token of the text and whether the word it belongs to is filler.
struct Token {
    range: std::ops::Range<usize>,
    filler: bool,
}

fn is_apostrophe(c: char) -> bool {
    c == '\'' || c == '\u{2019}'
}

/// A word cut at its first apostrophe, with the `n` of a trailing `n't`; a word without an
/// apostrophe or starting with one stays.
fn cut_apostrophe(word: &str) -> &str {
    let Some((at, c)) = word.char_indices().find(|&(_, c)| is_apostrophe(c)) else {
        return word;
    };
    if at == 0 {
        return word;
    }
    let (head, rest) = (&word[..at], &word[at + c.len_utf8()..]);
    let trailing_t = rest
        .strip_prefix(['t', 'T'])
        .is_some_and(|after| !after.chars().any(char::is_alphanumeric));
    match head.strip_suffix(['n', 'N']) {
        Some(stem) if trailing_t => stem,
        _ => head,
    }
}

/// Analyses one text node.
pub fn analyze(text: &str) -> Analysis {
    let cut: Vec<&str> = words(text)
        .into_iter()
        .map(|w| cut_apostrophe(&text[w]))
        .filter(|w| !w.is_empty())
        .collect();
    analyze_words(&cut.join(" "))
}

/// Analyses a text node whose words are cut.
fn analyze_words(text: &str) -> Analysis {
    let words = words(text);
    let mut tokens = Vec::new();
    let spans: Vec<_> = words
        .iter()
        .map(|w| {
            let start = tokens.len();
            word_tokens(text, w.clone(), &mut tokens);
            start..tokens.len()
        })
        .collect();
    let cleaned: Vec<_> = words.iter().map(|w| clean(&text[w.clone()])).collect();
    let parts: Vec<Vec<String>> = cleaned
        .iter()
        .map(|c| {
            code_tokens(c.text, 0)
                .into_iter()
                .map(|r| normalize(&c.text[r]))
                .collect()
        })
        .collect();
    let all_filler = |p: &[String]| p.iter().all(|t| is_filler(t));
    let is_one = |p: &[String], word: &str| p.len() == 1 && p[0] == word;
    let filler = |i: usize| {
        !cleaned[i].reduced
            && (all_filler(&parts[i])
                || is_one(&parts[i], "search")
                    && i + 1 < words.len()
                    && (is_one(&parts[i + 1], "for")
                        || i == 0 && !parts[i + 1].is_empty() && all_filler(&parts[i + 1])))
    };
    let content: Vec<usize> = (0..words.len())
        .filter(|&i| !cleaned[i].text.is_empty() && !filler(i))
        .collect();
    let request = |i: usize| {
        !cleaned[i].quoted
            && !cleaned[i].call
            && parts[i].iter().all(|t| REQUEST_WORDS.contains(&t.as_str()))
    };
    let mut roles = vec![Role::Filler; words.len()];
    let keep: Vec<usize> = if content.iter().all(|&i| request(i)) {
        content
    } else {
        let (requests, keep): (Vec<usize>, _) = content.into_iter().partition(|&i| request(i));
        for i in requests {
            roles[i] = Role::Request;
        }
        keep
    };
    let name = |i: usize| is_identifier(cleaned[i].text) || is_qualified(cleaned[i].text);
    if let [only] = keep[..]
        && name(only)
    {
        let c = &cleaned[only];
        roles[only] = if has_shape(c.text) || c.quoted || c.call {
            Role::Symbol
        } else {
            Role::Context
        };
    } else {
        for &i in &keep {
            roles[i] = if has_shape(cleaned[i].text) {
                Role::Symbol
            } else {
                Role::Context
            };
            if roles[i] == Role::Context && (cleaned[i].call || cleaned[i].quoted) && name(i) {
                roles[i] = Role::Symbol;
            }
        }
    }

    let mut terms = Terms::default();
    for (i, c) in cleaned.iter().enumerate() {
        match roles[i] {
            Role::Symbol => terms.add_symbol(c.text),
            Role::Context | Role::Request => {
                let request = roles[i] == Role::Request;
                for part in c
                    .text
                    .chars()
                    .flat_map(char::to_lowercase)
                    .collect::<String>()
                    .split(PART_SEPARATORS)
                    .filter(|p| !p.is_empty())
                {
                    if part.chars().count() >= MIN_WORD_TERM_CHARS
                        && (request || !STOP_WORDS.contains(&part))
                    {
                        terms.add(part, request, false);
                    }
                }
            }
            Role::Filler => {}
        }
    }
    let terms = terms.finish();

    let mut module = Vec::new();
    let mut module_words = 0;
    for &i in &keep {
        let before = module.len();
        module.extend(
            tokens[spans[i].clone()]
                .iter()
                .filter(|t| !t.filler)
                .map(|t| &text[t.range.clone()]),
        );
        if module.len() > before {
            module_words += 1;
        }
    }
    let lowered: Vec<String> = cleaned
        .iter()
        .filter(|c| !c.text.is_empty())
        .map(|c| c.text.chars().flat_map(char::to_lowercase).collect())
        .collect();
    Analysis {
        terms,
        module_text: module.join(" "),
        preference: TraitPreference {
            tests: lowered.iter().any(|w| w == "tests" || w == "testing")
                || lowered.last().is_some_and(|w| w == "test"),
            generated: lowered
                .iter()
                .any(|w| GENERATED_WORDS.contains(&w.as_str())),
        },
        module_words,
    }
}

/// Terms distinct by text and kind, in the order of their first occurrence, each with its
/// greatest role.
#[derive(Default)]
struct Terms {
    terms: Vec<Term>,
    index: std::collections::HashMap<(String, TermKind), usize>,
}

impl Terms {
    fn add(&mut self, text: &str, request: bool, symbol: bool) {
        let kind = if symbol {
            TermKind::Symbol
        } else {
            TermKind::Word
        };
        let role = if request {
            TermRole::Request
        } else {
            TermRole::Topic
        };
        match self.index.entry((text.to_owned(), kind)) {
            std::collections::hash_map::Entry::Occupied(at) => {
                let term = &mut self.terms[*at.get()];
                term.role = term.role.max(role);
            }
            std::collections::hash_map::Entry::Vacant(at) => {
                at.insert(self.terms.len());
                let stem = if symbol { text.to_owned() } else { stem(text) };
                self.terms.push(Term {
                    text: text.to_owned(),
                    kind,
                    role,
                    variants: if stem == text { vec![] } else { vec![stem] },
                });
            }
        }
    }

    /// The terms of a symbol word: a qualified name gives its last part, then its qualifiers.
    fn add_symbol(&mut self, word: &str) {
        if !is_qualified(word) {
            self.add(word, false, true);
            return;
        }
        let joined = word.replace("::", ".");
        let names: Vec<&str> = joined.split('.').collect();
        let (last, qualifiers) = names.split_last().expect("qualified name");
        self.add(last, false, true);
        for name in qualifiers {
            self.add(name, false, true);
        }
    }

    /// The terms with a part in one of their forms.
    fn finish(mut self) -> Vec<Term> {
        self.terms
            .retain(|term| term.forms().any(|f| parts(f).next().is_some()));
        self.terms
    }
}

/// The first suffix rule that leaves at least four UTF-16 units, or the word.
fn stem(word: &str) -> String {
    let units = word.encode_utf16().count();
    for (suffix, replacement) in SUFFIXES {
        if let Some(base) = word.strip_suffix(suffix)
            && units - suffix.len() + replacement.len() >= 4
        {
            return format!("{base}{replacement}");
        }
    }
    word.to_owned()
}

/// The byte ranges of the whitespace-separated words.
fn words(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut words = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(s)) => {
                words.push(s..i);
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        words.push(s..text.len());
    }
    words
}

fn clean(word: &str) -> Cleaned<'_> {
    let quoted = word.starts_with(['`', '"', '\'']);
    let lead = word.trim_start_matches(LEAD);
    if let Some(open) = lead.find('(') {
        let name = &lead[..open];
        if is_identifier(name) || is_qualified(name) {
            return Cleaned {
                text: name,
                quoted,
                call: true,
                reduced: true,
            };
        }
    }
    let mut bare = lead.trim_end_matches(TRAIL_PUNCTUATION);
    let call = bare.ends_with("()");
    if call {
        bare = &bare[..bare.len() - 2];
    }
    let bare = bare.trim_end_matches(TRAIL);
    let unchanged = |text| Cleaned {
        text,
        quoted: false,
        call: false,
        reduced: false,
    };
    if bare.is_empty() {
        return unchanged(if word.chars().any(word_char) {
            word
        } else {
            ""
        });
    }
    if is_plain(bare) || is_qualified(bare) || is_path(bare) {
        Cleaned {
            text: bare,
            quoted,
            call,
            reduced: false,
        }
    } else {
        unchanged(word)
    }
}

/// Letters and numbers; `_` and every other character separate words.
fn word_char(c: char) -> bool {
    c.is_alphabetic() || c.is_numeric()
}

fn identifier_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `[A-Za-z_][A-Za-z0-9_]*`
fn is_identifier(s: &str) -> bool {
    s.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && s.bytes().all(identifier_byte)
}

/// Identifiers joined by `.` or `::`, at least two.
fn is_qualified(s: &str) -> bool {
    let joined = s.replace("::", ".");
    joined.contains('.') && joined.split('.').all(is_identifier)
}

/// Identifier bytes with single inner `'` or `-` separators.
fn is_plain(s: &str) -> bool {
    s.split(['\'', '-'])
        .all(|p| !p.is_empty() && p.bytes().all(identifier_byte))
}

/// `[A-Za-z0-9_.-]+` segments joined by single `/`, optionally ending in `/`.
fn is_path(s: &str) -> bool {
    let body = s.strip_suffix('/').unwrap_or(s);
    !body.is_empty()
        && body.split('/').all(|x| {
            !x.is_empty()
                && x.bytes()
                    .all(|b| identifier_byte(b) || b == b'.' || b == b'-')
        })
}

/// CamelCase, an uppercase run followed by a lowercase letter, `_`, a number, `.`, `::` or a
/// trailing `()`.
fn has_shape(s: &str) -> bool {
    if s.contains(['_', '.'])
        || s.contains("::")
        || s.ends_with("()")
        || s.chars().any(char::is_numeric)
    {
        return true;
    }
    let b = s.as_bytes();
    (1..b.len()).any(|i| {
        b[i - 1].is_ascii_lowercase() && b[i].is_ascii_uppercase()
            || i >= 2
                && b[i - 2].is_ascii_uppercase()
                && b[i - 1].is_ascii_uppercase()
                && b[i].is_ascii_lowercase()
    })
}

fn is_filler(token: &str) -> bool {
    FILLER_WORDS.contains(&token)
}

/// A code token lowercased.
fn normalize(token: &str) -> String {
    token.chars().flat_map(char::to_lowercase).collect()
}

/// Appends the code tokens of `text[range]`, each marked filler when every token of its word
/// (a run of letters, numbers and `_`) is a filler word.
fn word_tokens(text: &str, range: std::ops::Range<usize>, tokens: &mut Vec<Token>) {
    let word = &text[range.clone()];
    let mut emit = |start: usize, end: usize| {
        let ranges = code_tokens(&word[start..end], range.start + start);
        let filler = ranges
            .iter()
            .all(|r| is_filler(&normalize(&text[r.clone()])));
        tokens.extend(ranges.into_iter().map(|range| Token { range, filler }));
    };
    let mut start = 0;
    for (i, c) in word.char_indices() {
        if c != '_' && !word_char(c) {
            if i > start {
                emit(start, i);
            }
            start = i + c.len_utf8();
        }
    }
    if word.len() > start {
        emit(start, word.len());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Lower,
    Upper,
    Digit,
    Other,
}

fn class(c: char) -> Class {
    if c.is_uppercase() {
        Class::Upper
    } else if c.is_alphabetic() {
        Class::Lower
    } else if c.is_numeric() {
        Class::Digit
    } else {
        Class::Other
    }
}

/// The byte ranges of the code tokens of `text`, offset by `offset`: runs of letters and numbers
/// that also end at case humps (`HttpClient`), acronym-to-word transitions (`RPCResult` gives
/// `RPC`, `Result`) and letter-digit transitions. Tokens of 40 UTF-8 bytes or more are dropped.
fn code_tokens(text: &str, offset: usize) -> Vec<std::ops::Range<usize>> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let at = |i: usize| chars.get(i).map_or(text.len(), |c| c.0);
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && class(chars[i].1) == Class::Other {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        let mut previous = class(chars[i].1);
        let mut two_upper = false;
        i += 1;
        let mut end = None;
        while i < chars.len() {
            let current = class(chars[i].1);
            match current {
                Class::Other => break,
                Class::Upper => {
                    if matches!(previous, Class::Lower | Class::Digit) {
                        break;
                    }
                    two_upper = true;
                }
                Class::Lower => {
                    // `RPCResult`: the last uppercase letter of the acronym starts the next token.
                    if previous == Class::Upper && two_upper {
                        end = Some(i - 1);
                        break;
                    }
                    if previous == Class::Digit {
                        break;
                    }
                    two_upper = false;
                }
                Class::Digit => {
                    if matches!(previous, Class::Lower | Class::Upper) {
                        break;
                    }
                }
            }
            previous = current;
            i += 1;
        }
        if let Some(end) = end {
            i = end;
        }
        let (from, to) = (at(start), at(i));
        if to - from < MAX_TOKEN_BYTES {
            tokens.push(offset + from..offset + to);
        }
    }
    tokens
}
