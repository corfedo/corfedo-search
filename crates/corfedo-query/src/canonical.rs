use crate::analysis::{self, Term, TermKind, TraitPreference};
use crate::*;
use std::collections::BTreeMap;

/// A structurally and semantically valid query with deterministic Boolean order, and the
/// analysis of its text nodes.
#[derive(Debug, Clone)]
pub struct PreparedQuery {
    ast: SearchAst,
    patterns: crate::validate::CompiledPatterns,
    text_terms: BTreeMap<String, Vec<Term>>,
    ranking_terms: Vec<Term>,
    module_text: String,
    trait_preference: TraitPreference,
    unsearched_texts: Vec<String>,
}

impl PreparedQuery {
    /// Checks the shape of the tree as sent, analyses every text node, removes the text nodes
    /// without terms with the groups and negations they leave empty, validates the remaining
    /// tree and normalises it.
    pub fn new(ast: SearchAst) -> Result<Self, ValidateError> {
        crate::validate::shape(&ast)?;
        let mut collected = Collected::default();
        collected.collect(&ast, false)?;
        let ast = remove(ast, &collected.text_terms).ok_or(ValidateError::NoTerms)?;
        let patterns = crate::validate::validate_patterns(&ast)?;
        let ast = normalize(ast);
        Ok(Self {
            ast,
            patterns,
            module_text: collected.module_text(),
            text_terms: collected.text_terms,
            ranking_terms: collected.ranking.into_values().collect(),
            trait_preference: collected.trait_preference,
            unsearched_texts: collected.unsearched,
        })
    }

    pub fn patterns(&self) -> &crate::validate::CompiledPatterns {
        &self.patterns
    }

    pub fn ast(&self) -> &SearchAst {
        &self.ast
    }

    /// The terms of the text node with `text`, which decide its truth, in analysis order; empty
    /// for a text that is not a node of the tree.
    pub fn text_terms(&self, text: &str) -> &[Term] {
        self.text_terms.get(text).map_or(&[], Vec::as_slice)
    }

    /// The terms of the text nodes and identifier phrases outside a negation, distinct by text
    /// and kind, each with its greatest role, ordered by kind and then text.
    pub fn ranking_terms(&self) -> &[Term] {
        &self.ranking_terms
    }

    /// The module texts of the text nodes outside a negation and then the texts of the
    /// identifier phrases outside a negation, each in the order of the tree as sent, separated by
    /// single spaces. Empty when fewer than two contributors give it (the words of those text
    /// nodes that put a token into their module text, and those identifier phrases) and when
    /// the query has no ranking terms.
    pub fn module_text(&self) -> &str {
        &self.module_text
    }

    /// The preferences of the text nodes outside a negation.
    pub fn trait_preference(&self) -> TraitPreference {
        self.trait_preference
    }

    /// The texts of the text nodes removed for having no terms, which the query does not search,
    /// in the order of the tree as sent, each once. Words without terms in a text node that has
    /// terms are not among them.
    pub fn unsearched_texts(&self) -> &[String] {
        &self.unsearched_texts
    }
}

/// The analysis of a tree as sent.
#[derive(Default)]
struct Collected {
    /// The terms of each text with terms.
    text_terms: BTreeMap<String, Vec<Term>>,
    ranking: BTreeMap<(TermKind, String), Term>,
    module: Vec<String>,
    /// The texts of the identifier phrases outside a negation.
    phrases: Vec<String>,
    /// The words of the text nodes outside a negation that put a token into the module text.
    module_words: usize,
    trait_preference: TraitPreference,
    /// The distinct texts without terms, in the order of the tree as sent.
    unsearched: Vec<String>,
    /// Terms and their bytes over all text nodes and identifier phrases.
    terms: usize,
    bytes: usize,
}

impl Collected {
    fn collect(&mut self, node: &SearchAst, negated: bool) -> Result<(), ValidateError> {
        match node {
            SearchAst::And(children) | SearchAst::Or(children) => {
                for child in children {
                    self.collect(child, negated)?;
                }
            }
            SearchAst::Not(inner) => self.collect(inner, true)?,
            SearchAst::Text { text } => {
                let analysis = analysis::analyze(text);
                self.count(&analysis.terms)?;
                if !negated {
                    self.rank(&analysis.terms);
                    if !analysis.module_text.is_empty() {
                        self.module.push(analysis.module_text);
                    }
                    self.module_words += analysis.module_words;
                    self.trait_preference = self.trait_preference.union(analysis.preference);
                }
                if !analysis.terms.is_empty() {
                    self.text_terms.insert(text.clone(), analysis.terms);
                } else if !self.unsearched.contains(text) {
                    self.unsearched.push(text.clone());
                }
            }
            SearchAst::Literal {
                text,
                field: None | Some(Field::Content),
                ..
            } => {
                let terms = analysis::phrase_terms(text);
                self.count(&terms)?;
                if !negated && !terms.is_empty() {
                    self.rank(&terms);
                    self.phrases.push(text.clone());
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn module_text(&self) -> String {
        if self.ranking.is_empty() || self.module_words + self.phrases.len() < 2 {
            return String::new();
        }
        [self.module.as_slice(), self.phrases.as_slice()]
            .concat()
            .join(" ")
    }

    fn count(&mut self, terms: &[Term]) -> Result<(), ValidateError> {
        self.terms += terms.len();
        self.bytes += terms.iter().map(Term::bytes).sum::<usize>();
        if self.terms > analysis::MAX_TERMS
            || self.bytes > analysis::MAX_TERM_BYTES
            || terms
                .iter()
                .any(|t| t.variants.len() > analysis::MAX_VARIANTS)
        {
            return Err(ValidateError::TooManyTerms);
        }
        Ok(())
    }

    fn rank(&mut self, terms: &[Term]) {
        for term in terms {
            self.ranking
                .entry((term.kind, term.text.clone()))
                .and_modify(|t| t.role = t.role.max(term.role))
                .or_insert_with(|| term.clone());
        }
    }
}

/// The tree without the text nodes that have no terms. A negation of a removed node is removed;
/// a group with one child is that child, and one left with none is removed. A group sent empty
/// stays, for validation to reject.
fn remove(ast: SearchAst, text_terms: &BTreeMap<String, Vec<Term>>) -> Option<SearchAst> {
    let children = |c: Vec<SearchAst>, and: bool| {
        let sent = c.len();
        let mut left: Vec<_> = c
            .into_iter()
            .filter_map(|n| remove(n, text_terms))
            .collect();
        match left.len() {
            0 if sent != 0 => None,
            1 => left.pop(),
            _ if and => Some(SearchAst::And(left)),
            _ => Some(SearchAst::Or(left)),
        }
    };
    match ast {
        SearchAst::Text { text } => text_terms
            .contains_key(&text)
            .then_some(SearchAst::Text { text }),
        SearchAst::Not(inner) => remove(*inner, text_terms).map(|n| SearchAst::Not(Box::new(n))),
        SearchAst::And(c) => children(c, true),
        SearchAst::Or(c) => children(c, false),
        other => Some(other),
    }
}

fn normalize(ast: SearchAst) -> SearchAst {
    match ast {
        SearchAst::And(children) => group(children, true),
        SearchAst::Or(children) => group(children, false),
        SearchAst::Not(inner) => SearchAst::Not(Box::new(normalize(*inner))),
        SearchAst::Literal {
            text,
            field,
            case_mode,
        } => SearchAst::Literal {
            text,
            field: Some(field.unwrap_or(Field::Content)),
            case_mode,
        },
        SearchAst::Regex {
            pattern,
            field,
            case_mode,
        } => SearchAst::Regex {
            pattern,
            field: Some(field.unwrap_or(Field::Content)),
            case_mode,
        },
        other => other,
    }
}

fn group(children: Vec<SearchAst>, and: bool) -> SearchAst {
    let mut flat = Vec::new();
    for child in children.into_iter().map(normalize) {
        match child {
            SearchAst::And(nested) if and => flat.extend(nested),
            SearchAst::Or(nested) if !and => flat.extend(nested),
            other => flat.push(other),
        }
    }
    flat.sort();
    flat.dedup();
    if flat.len() == 1 {
        return flat.pop().expect("one child");
    }
    if and {
        SearchAst::And(flat)
    } else {
        SearchAst::Or(flat)
    }
}

impl PartialEq for PreparedQuery {
    fn eq(&self, rhs: &Self) -> bool {
        self.ast == rhs.ast
    }
}

impl Eq for PreparedQuery {}
