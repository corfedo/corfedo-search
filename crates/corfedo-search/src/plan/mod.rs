//! One owned canonical query compiled to matchers and text leaves: candidate sets per shard,
//! whether they are exact, and the three-valued truth of the tree for a file.
mod ascii;
pub(crate) mod candidates;
mod evaluate;
pub(crate) mod literal;
mod lower;
mod matching;
pub(crate) mod postings;
pub(crate) mod requirement;
pub(crate) mod sets;
pub mod tokens;
use crate::{
    SearchError,
    superindex::{Family, ShardSet, Superindex},
};
use corfedo_model::{ByteRange, WorkMeter};
use corfedo_query::*;
use corfedo_shard::{Cursor, ShardReader, grams::UNIT_TEXT_BYTES};
use evaluate::Evaluation;
use literal::LiteralMatcher;
use matching::{Occurrences, match_bytes};
use requirement::Requirement;
use sets::{Bitmap, Candidates};
use tokens::TermForms;
#[derive(Debug, Clone)]
enum Expr {
    All,
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Leaf(usize),
    /// A text node: the index of its terms' forms in [`QueryPlan::texts`].
    Text(usize),
}

#[derive(Debug, Clone)]
#[allow(
    clippy::large_enum_variant,
    reason = "memchr's x86_64 memmem searcher state is large; boxing it adds an indirection or allocation on the scan path"
)]
enum Matcher {
    Bytes {
        needle: String,
        case: bool,
        exact: bool,
        ci: Option<LiteralMatcher>,
    },
    Regex(regex::bytes::Regex),
    Glob(globset::GlobMatcher),
    Kind(SymbolKind),
    Words {
        words: Vec<String>,
        phrase: bool,
    },
}

#[derive(Debug, Clone)]
struct Leaf {
    field: Field,
    matcher: Matcher,
    /// Kinds a symbol-name match is restricted to.
    kinds: SymbolKinds,
    requirement: Requirement,
    /// How a content regex is verified within the content units of a file with several.
    rule: UnitRule,
}

impl Leaf {
    /// Whether every match lies inside the content unit where it starts: a literal of at
    /// most [`UNIT_TEXT_BYTES`].
    fn unit_verified(&self) -> bool {
        matches!(&self.matcher, Matcher::Bytes { needle, exact: false, .. }
            if needle.len() <= UNIT_TEXT_BYTES)
    }
}

/// How a content regex is verified in a file with several content units. A regex is
/// verified in units only when its requirement has a part, a key set or a choice of key
/// sets ([`Requirement::key_choices`]), every match holding one of the part's texts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnitRule {
    /// Over the whole file.
    Whole,
    /// Every match is at most [`UNIT_TEXT_BYTES`] long, so it lies inside the unit where it
    /// starts, and that unit holds a text of every part.
    Bounded,
    /// No match contains `\n`, so every match lies on one line, which intersects a unit
    /// holding a text of each part.
    Lines,
}

/// The value of a tree or node for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    True,
    False,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct QueryPlan {
    query: PreparedQuery,
    expression: Expr,
    leaves: Vec<Leaf>,
    /// The forms of each text node's terms.
    texts: Vec<Vec<TermForms>>,
    preparation_units: u64,
}

impl QueryPlan {
    pub fn new(ast: SearchAst) -> Result<Self, SearchError> {
        Self::from_prepared(PreparedQuery::new(ast)?)
    }

    /// Whether the tree has a text node.
    pub fn has_text(&self) -> bool {
        !self.texts.is_empty()
    }

    pub fn query(&self) -> &PreparedQuery {
        &self.query
    }

    pub fn preparation_units(&self) -> u64 {
        self.preparation_units
    }

    pub(crate) fn match_single_text(
        &self,
        text: &[u8],
        meter: &mut WorkMeter,
    ) -> Option<Option<((usize, usize), bool)>> {
        debug_assert_eq!(self.leaves.len(), 1);
        let matcher = &self.leaves[0].matcher;
        let span = match_bytes(matcher, text, 0, meter)?;
        Some(span.map(|span| {
            let exact = matches!(matcher, Matcher::Bytes { needle, .. }
                if needle.as_bytes() == &text[span.0..span.1]);
            (span, exact)
        }))
    }

    pub fn candidate_shards(&self, index: &Superindex, meter: &mut WorkMeter) -> Option<ShardSet> {
        #[cfg(feature = "allocation-profile")]
        let started = std::time::Instant::now();
        let result = (|| index.mask(self.shard_expr(&self.expression, index, meter)?, meter))();
        #[cfg(feature = "allocation-profile")]
        crate::measurements::update(|c| c.superindex_ns += started.elapsed().as_nanos() as u64);
        result
    }

    fn shard_expr(
        &self,
        expr: &Expr,
        index: &Superindex,
        meter: &mut WorkMeter,
    ) -> Option<ShardSet> {
        if !meter.spend(1) {
            return None;
        }
        match expr {
            Expr::All | Expr::Not(_) | Expr::Text(_) => Some(ShardSet::All),
            Expr::And(children) | Expr::Or(children) => {
                let union = matches!(expr, Expr::Or(_));
                let mut out = if union {
                    ShardSet::Bits(Bitmap::new(index.ordinal_universe()))
                } else {
                    ShardSet::All
                };
                if union && !meter.spend(u64::from(index.ordinal_universe()).div_ceil(64) * 8) {
                    return None;
                }
                for child in children {
                    out = out.combine(self.shard_expr(child, index, meter)?, union, meter)?;
                    if (union && matches!(out, ShardSet::All)) || (!union && out.is_empty()) {
                        break;
                    }
                }
                Some(out)
            }
            Expr::Leaf(i) => {
                let leaf = &self.leaves[*i];
                let family = match leaf.field {
                    Field::Content => Family::Content,
                    Field::SymbolName => Family::Symbols,
                    Field::Language => Family::Languages,
                    _ => return Some(ShardSet::All),
                };
                shard_requirement(&leaf.requirement, family, index, meter)
            }
        }
    }

    pub(crate) fn shard_context<'a>(&self, reader: &'a ShardReader) -> ShardContext<'a> {
        ShardContext {
            reader,
            symbols: vec![None; self.leaves.len()],
            cache: vec![None; self.leaves.len()],
            units: vec![None; self.leaves.len()],
            texts: vec![None; self.texts.len()],
            records: vec![None; self.leaves.len()],
            positive: Vec::new(),
            cursors: Vec::new(),
            next: Vec::new(),
            declarations: Vec::new(),
            postings: Vec::new(),
        }
    }
}

/// Per-shard state and scratch reused by every file evaluation in the shard.
pub(crate) struct ShardContext<'a> {
    reader: &'a ShardReader,
    symbols: Vec<Option<Candidates>>,
    cache: Vec<Option<Evaluation>>,
    /// Candidate content units of unit-verified leaves, when the shard has a file with more
    /// than one unit and the leaf's candidates were computed.
    units: Vec<Option<Candidates>>,
    /// Per text node, the files for which it is true, once computed.
    texts: Vec<Option<Candidates>>,
    /// Per leaf whose set is read from the file records, that set, once computed.
    records: Vec<Option<Candidates>>,
    positive: Vec<usize>,
    cursors: Vec<Occurrences<'a>>,
    next: Vec<Option<ByteRange>>,
    /// Name ranges of the declarations named by positive symbol-name leaves.
    declarations: Vec<ByteRange>,
    /// Posting cursors of the leaf being intersected.
    postings: Vec<Cursor<'a>>,
}

fn shard_requirement(
    requirement: &Requirement,
    family: Family,
    index: &Superindex,
    meter: &mut WorkMeter,
) -> Option<ShardSet> {
    if !meter.spend(1) {
        return None;
    }
    match requirement {
        Requirement::All => Some(ShardSet::All),
        Requirement::Keys(_) | Requirement::Prefix(_) => {
            if !meter.spend(u64::from(index.ordinal_universe()).div_ceil(64) * 8) {
                return None;
            }
            let mut out = Bitmap::new(index.ordinal_universe());
            index.requirement(family, requirement, &mut out, meter)?;
            Some(ShardSet::Bits(out))
        }
        Requirement::And(children) | Requirement::Or(children) => {
            let union = matches!(requirement, Requirement::Or(_));
            let mut out = if union {
                if !meter.spend(u64::from(index.ordinal_universe()).div_ceil(64) * 8) {
                    return None;
                }
                ShardSet::Bits(Bitmap::new(index.ordinal_universe()))
            } else {
                ShardSet::All
            };
            for child in children {
                out = out.combine(
                    shard_requirement(child, family, index, meter)?,
                    union,
                    meter,
                )?;
                if (union && matches!(out, ShardSet::All)) || (!union && out.is_empty()) {
                    break;
                }
            }
            Some(out)
        }
    }
}
