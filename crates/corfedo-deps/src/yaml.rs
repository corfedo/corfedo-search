//! YAML documents read into one dynamic value tree.
//!
//! Plain scalars resolve by the YAML 1.2 core schema: only `true` and `false` (in three spellings) are booleans, and
//! integers with leading zeros, digit separators or an uppercase radix prefix stay strings. `<<` is an ordinary key.
//! A node with a local tag (`!name`, or the non-specific `!`) is a [`Value::Tagged`]: the accessors see through the
//! tag, a pattern match does not. A repeated mapping key fails the document.
//!
//! Parsing is bounded so that a file costs time and memory in proportion to its length: nesting deeper than
//! `MAX_DEPTH`, more nodes or parser events than about twice what a lockfile of the registry's maximum size holds, and
//! aliases that replay or anchors that record more events than such a lockfile holds, fail the document before its
//! tree grows. Mapping keys hash with a seed chosen per process, so that an input cannot make many keys share a hash.

use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::sync::LazyLock;

use indexmap::{Equivalent, IndexMap};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_saphyr::budget::BudgetBreach;
use serde_saphyr::options::{DuplicateKeyPolicy, MergeKeyPolicy, NonFiniteFloatPolicy};
use serde_saphyr::{Error, Options};

use crate::registry::MAX_DEPENDENCY_FILE_BYTES;

pub type Sequence = Vec<Value>;

/// The deepest nesting of sequences and mappings a document may have, aliases included.
const MAX_DEPTH: usize = 128;

/// The most parser events that aliases may replay in one input: more than twice what the aliases of a lockfile of
/// the maximum size replay when every entry refers to shared anchors.
const MAX_REPLAYED_EVENTS: usize = 2 << 20;

/// The most parser events that anchors may record in one input, counted once for each anchor that encloses them:
/// about as many as a lockfile of the maximum size holds in total.
const MAX_ANCHORED_EVENTS: usize = 1 << 20;

/// The most nodes (scalars, sequences and mappings) one input may produce, those that aliases replay included: about
/// twice the 1.1 million of a lockfile of the maximum size whose entries all refer to shared anchors.
const MAX_NODES: usize = 2_000_000;

/// The most parser events one input may produce, those that aliases replay included: about twice the 1.5 million of
/// the lockfile that `MAX_NODES` describes.
const MAX_EVENTS: usize = 3_000_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Sequence(Sequence),
    Mapping(Box<Mapping>),
    Tagged(Box<TaggedValue>),
}

/// The variant hashes first, so that values of different variants hash apart.
impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Value::Null => state.write_u8(0),
            Value::Bool(b) => {
                state.write_u8(1);
                b.hash(state);
            }
            Value::Number(n) => {
                state.write_u8(2);
                n.hash(state);
            }
            Value::String(s) => StrKey(s).hash(state),
            Value::Sequence(s) => {
                state.write_u8(4);
                s.hash(state);
            }
            Value::Mapping(m) => {
                state.write_u8(5);
                m.hash(state);
            }
            Value::Tagged(t) => {
                state.write_u8(6);
                t.hash(state);
            }
        }
    }
}

/// A string key looked up without building a [`Value`]: it hashes and compares as [`Value::String`] does.
struct StrKey<'a>(&'a str);

impl Hash for StrKey<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u8(3);
        self.0.hash(state);
    }
}

impl Equivalent<Value> for StrKey<'_> {
    fn equivalent(&self, key: &Value) -> bool {
        matches!(key, Value::String(s) if s == self.0)
    }
}

/// A node with a local tag.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TaggedValue {
    tag: String,
    value: Value,
}

#[derive(Clone, Copy, Debug)]
pub enum Number {
    Positive(u64),
    Negative(i64),
    Float(f64),
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Number::Positive(n) => write!(f, "{n}"),
            Number::Negative(n) => write!(f, "{n}"),
            Number::Float(n) if n.is_nan() => f.write_str(".nan"),
            Number::Float(n) if n.is_infinite() => f.write_str(if n.is_sign_negative() {
                "-.inf"
            } else {
                ".inf"
            }),
            // The shortest text that reads back as the same float, with a fraction or an exponent: `6.0`, `1e-7`,
            // `1e21`.
            Number::Float(n) => {
                let text =
                    serde_json::Number::from_f64(n).map_or_else(String::new, |n| n.to_string());
                f.write_str(&text.replacen("e+", "e", 1))
            }
        }
    }
}

/// Floats compare by value, except that every NaN equals every other.
impl PartialEq for Number {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Number::Positive(a), Number::Positive(b)) => a == b,
            (Number::Negative(a), Number::Negative(b)) => a == b,
            (Number::Float(a), Number::Float(b)) => a == b || a.is_nan() && b.is_nan(),
            _ => false,
        }
    }
}

impl Eq for Number {}

/// The variant hashes first. A float hashes by its bits, except that `0.0` and `-0.0` hash alike and so do all NaNs,
/// as they compare equal.
impl Hash for Number {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match *self {
            Number::Positive(n) => {
                state.write_u8(0);
                n.hash(state);
            }
            Number::Negative(n) => {
                state.write_u8(1);
                n.hash(state);
            }
            Number::Float(n) => {
                state.write_u8(2);
                let bits = if n == 0.0 {
                    0
                } else if n.is_nan() {
                    f64::NAN.to_bits()
                } else {
                    n.to_bits()
                };
                bits.hash(state);
            }
        }
    }
}

/// Entries in document order. Mappings with the same entries in different orders are equal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mapping {
    map: IndexMap<Value, Value>,
}

/// The hasher of a mapping's entries, seeded once per process.
static ENTRY_HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);

impl Hash for Mapping {
    /// Equal mappings may hold their entries in different orders, so the length and the wrapping sum of the entry
    /// hashes stand for the entries.
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_usize(self.map.len());
        let sum = self.map.iter().fold(0u64, |sum, entry| {
            sum.wrapping_add(ENTRY_HASHER.hash_one(entry))
        });
        sum.hash(state);
    }
}

impl Mapping {
    pub fn new() -> Self {
        Self::default()
    }

    /// The value of a string key.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.map.get(&StrKey(key))
    }

    pub fn insert(&mut self, key: Value, value: Value) -> Option<Value> {
        self.map.insert(key, value)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn iter(&self) -> indexmap::map::Iter<'_, Value, Value> {
        self.map.iter()
    }

    pub fn keys(&self) -> indexmap::map::Keys<'_, Value, Value> {
        self.map.keys()
    }
}

impl<'a> IntoIterator for &'a Mapping {
    type Item = (&'a Value, &'a Value);
    type IntoIter = indexmap::map::Iter<'a, Value, Value>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl Value {
    /// The value without its local tag.
    fn untagged(&self) -> &Value {
        match self {
            Value::Tagged(tagged) => &tagged.value,
            value => value,
        }
    }

    /// The value of a string key of a mapping.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_mapping()?.get(key)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self.untagged() {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.untagged() {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_mapping(&self) -> Option<&Mapping> {
        match self.untagged() {
            Value::Mapping(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_sequence(&self) -> Option<&Sequence> {
        match self.untagged() {
            Value::Sequence(s) => Some(s),
            _ => None,
        }
    }

    pub fn is_mapping(&self) -> bool {
        self.as_mapping().is_some()
    }

    pub fn is_null(&self) -> bool {
        matches!(self.untagged(), Value::Null)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_owned())
    }
}

impl<'de> Deserialize<'de> for Value {
    /// Reads the node's tag together with the node, which only a YAML deserializer reports; others read the node
    /// alone.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let serde_saphyr::Tagged(Node(value), tag) = Deserialize::deserialize(deserializer)?;
        Ok(match tag {
            Some(tag) if tag.starts_with('!') => {
                Value::Tagged(Box::new(TaggedValue { tag, value }))
            }
            _ => value,
        })
    }
}

/// A node read without its tag.
struct Node(Value);

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(NodeVisitor).map(Node)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any YAML value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Value::deserialize(deserializer)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(match u64::try_from(v) {
            Ok(v) => Number::Positive(v),
            Err(_) => Number::Negative(v),
        }))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(Number::Positive(v)))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Value::Number(Number::Float(v)))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut sequence = Sequence::new();
        while let Some(element) = seq.next_element()? {
            sequence.push(element);
        }
        Ok(Value::Sequence(sequence))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut mapping = Mapping::new();
        while let Some(key) = map.next_key::<Value>()? {
            match mapping.map.entry(key) {
                indexmap::map::Entry::Occupied(_) => {
                    return Err(de::Error::custom("duplicate mapping key"));
                }
                indexmap::map::Entry::Vacant(entry) => {
                    entry.insert(map.next_value()?);
                }
            }
        }
        Ok(Value::Mapping(Box::new(mapping)))
    }
}

/// Scalar resolution as described for the module, and budgets for inputs of at most `MAX_DEPENDENCY_FILE_BYTES`. Such
/// an input needs two bytes for an alias or an anchor, so the budgets that can fail it are those on documents,
/// nesting (flow collections included), nodes, parser events, alias replay, anchor recording and scalar text (aliases
/// included, eight times the largest file).
fn options(max_documents: usize) -> Options {
    serde_saphyr::options! {
        strict_booleans: true,
        leading_zero_numbers_as_strings: true,
        allow_numeric_underscores: false,
        lowercase_radix_prefixes_only: true,
        non_finite_float_policy: NonFiniteFloatPolicy::PassThrough,
        merge_keys: MergeKeyPolicy::AsOrdinary,
        duplicate_keys: DuplicateKeyPolicy::PassThrough,
        bom_inside_document_as_content: true,
        ignore_binary_tag_for_string: true,
        block_scalar_indent_at_least_one: true,
        with_snippet: false,
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: MAX_REPLAYED_EVENTS,
        },
        budget: serde_saphyr::budget! {
            max_documents: max_documents,
            max_depth: MAX_DEPTH,
            flow_nesting_limit: MAX_DEPTH,
            max_events: MAX_EVENTS,
            max_nodes: MAX_NODES,
            max_aliases: MAX_DEPENDENCY_FILE_BYTES,
            max_anchors: MAX_DEPENDENCY_FILE_BYTES,
            enforce_alias_anchor_ratio: false,
            max_recorded_anchor_events: MAX_ANCHORED_EVENTS,
            max_recorded_anchor_bytes: 8 * MAX_DEPENDENCY_FILE_BYTES,
            max_total_scalar_bytes: 8 * MAX_DEPENDENCY_FILE_BYTES,
        },
    }
}

/// The single document of `input`.
pub fn from_str(input: &str) -> Result<Value, Error> {
    serde_saphyr::from_str_with_options(input, options(1))
}

/// The documents of `input` other than empty and null ones, or `None` once the stream starts more than
/// `max_documents` documents; parsing stops there.
pub fn documents(input: &str, max_documents: usize) -> Result<Option<Vec<Value>>, Error> {
    match serde_saphyr::from_multiple_with_options(input, options(max_documents)) {
        Ok(documents) => Ok(Some(documents)),
        Err(Error::Budget {
            breach: BudgetBreach::Documents { .. },
            ..
        }) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "../tests/unit/yaml.rs"]
mod unit_tests;
