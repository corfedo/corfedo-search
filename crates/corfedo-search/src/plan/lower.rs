//! Lowering of a prepared query's AST into the plan's expression tree: one leaf per field
//! matcher with its gram requirement and unit rule, one text node per free-text term group, and
//! the children of each `AND` and `OR` ordered by evaluation cost. The plan's literal matchers
//! are prepared here and its preparation units counted.
use super::{
    Expr, Leaf, Matcher, QueryPlan, UnitRule,
    literal::LiteralMatcher,
    requirement::{Grams, Requirement},
    tokens::TermForms,
};
use crate::SearchError;
use corfedo_query::*;
use corfedo_shard::grams::UNIT_TEXT_BYTES;

impl QueryPlan {
    pub fn from_prepared(query: PreparedQuery) -> Result<Self, SearchError> {
        let mut leaves = vec![];
        let mut texts = vec![];
        let expression = lower(query.ast(), &query, &mut leaves, &mut texts);
        for leaf in &mut leaves {
            if let Matcher::Bytes {
                needle,
                case,
                exact: false,
                ci,
            } = &mut leaf.matcher
            {
                *ci = Some(LiteralMatcher::new_sensitive(needle, *case));
            }
        }
        let preparation_units = leaves
            .iter()
            .map(|l| match &l.matcher {
                Matcher::Regex(_) | Matcher::Glob(_) => MAX_REGEX_PROGRAM_BYTES as u64,
                Matcher::Bytes { needle, ci, .. } => {
                    (needle.len() + ci.as_ref().map_or(0, LiteralMatcher::memory_usage)) as u64
                }
                Matcher::Words { words, .. } => words.iter().map(String::len).sum::<usize>() as u64,
                _ => 1,
            })
            .sum::<u64>()
            + texts
                .iter()
                .flatten()
                .map(|t: &TermForms| {
                    t.content()
                        .iter()
                        .chain(t.path())
                        .map(String::len)
                        .sum::<usize>() as u64
                })
                .sum::<u64>()
            + (leaves.len() + texts.len()) as u64;
        Ok(Self {
            query,
            expression,
            leaves,
            texts,
            preparation_units,
        })
    }
}

fn lower(
    ast: &SearchAst,
    prepared: &PreparedQuery,
    leaves: &mut Vec<Leaf>,
    texts: &mut Vec<Vec<TermForms>>,
) -> Expr {
    match ast {
        SearchAst::MatchAll => Expr::All,
        SearchAst::Text { text } => {
            texts.push(
                prepared
                    .text_terms(text)
                    .iter()
                    .map(TermForms::new)
                    .collect(),
            );
            Expr::Text(texts.len() - 1)
        }
        SearchAst::And(c) | SearchAst::Or(c) => {
            let mut out: Vec<_> = c
                .iter()
                .map(|n| lower(n, prepared, leaves, texts))
                .collect();
            out.sort_by_key(|e| cost(e, leaves));
            if matches!(ast, SearchAst::And(_)) {
                Expr::And(out)
            } else {
                Expr::Or(out)
            }
        }
        SearchAst::Not(c) => Expr::Not(Box::new(lower(c, prepared, leaves, texts))),
        _ => {
            let (field, matcher) = match ast {
                SearchAst::Literal {
                    text,
                    field,
                    case_mode,
                } => {
                    let f = field.unwrap_or(Field::Content);
                    (
                        f,
                        Matcher::Bytes {
                            needle: text.clone(),
                            ci: None,
                            case: !matches!(f, Field::Language | Field::Extension)
                                && case_mode.literal_sensitive(text),
                            exact: matches!(f, Field::Language | Field::Extension),
                        },
                    )
                }
                SearchAst::Regex {
                    pattern,
                    field,
                    case_mode,
                } => (
                    field.unwrap_or(Field::Content),
                    Matcher::Regex(
                        prepared.patterns().regexes[&(
                            pattern.clone(),
                            case_mode.regex_sensitive(pattern).expect("validated regex"),
                        )]
                            .clone(),
                    ),
                ),
                SearchAst::Filter(f) => match f {
                    FilterAst::PathContains(s) => (
                        Field::Path,
                        Matcher::Bytes {
                            needle: s.clone(),
                            ci: None,
                            case: true,
                            exact: false,
                        },
                    ),
                    FilterAst::PathGlob(s) => (
                        Field::Path,
                        Matcher::Glob(prepared.patterns().globs[s].clone()),
                    ),
                    FilterAst::PathRegex(s) => (
                        Field::Path,
                        Matcher::Regex(prepared.patterns().regexes[&(s.clone(), true)].clone()),
                    ),
                    FilterAst::Language(s) => (
                        Field::Language,
                        Matcher::Bytes {
                            needle: s.clone(),
                            ci: None,
                            case: false,
                            exact: true,
                        },
                    ),
                    FilterAst::SymbolKind(k) => (Field::SymbolName, Matcher::Kind(*k)),
                    FilterAst::SymbolName(m) | FilterAst::Symbol { name: m, .. } => {
                        (Field::SymbolName, name_matcher(m, prepared))
                    }
                },
                _ => unreachable!(),
            };
            let kinds = match ast {
                SearchAst::Filter(FilterAst::Symbol { kinds, .. }) => *kinds,
                _ => SymbolKinds::ALL,
            };
            let index = leaves.len();
            let regex_case = match ast {
                SearchAst::Regex {
                    pattern, case_mode, ..
                }
                | SearchAst::Filter(
                    FilterAst::SymbolName(SymbolNameMatcher::Regex { pattern, case_mode })
                    | FilterAst::Symbol {
                        name: SymbolNameMatcher::Regex { pattern, case_mode },
                        ..
                    },
                ) => case_mode.regex_sensitive(pattern).expect("validated regex"),
                _ => true,
            };
            let grams = match field {
                Field::Content => Some(Grams::Quadgrams),
                Field::SymbolName | Field::Path | Field::Filename | Field::Extension => {
                    Some(Grams::Trigrams)
                }
                _ => None,
            };
            // Filename and extension matches are substrings of the path, so the
            // requirement of their text over path postings is a superset.
            let requirement = match (&matcher, grams) {
                (Matcher::Regex(regex), Some(grams)) => {
                    Requirement::regex(regex.as_str(), regex_case, grams)
                }
                (Matcher::Bytes { needle, .. }, Some(grams)) => {
                    Requirement::literal(needle.as_bytes(), grams)
                }
                (Matcher::Words { words, .. }, Some(grams)) => Requirement::and(
                    words
                        .iter()
                        .map(|w| Requirement::literal(w.as_bytes(), grams))
                        .collect(),
                    grams,
                ),
                (Matcher::Glob(glob), Some(grams)) => {
                    Requirement::regex(glob.glob().regex(), true, grams)
                }
                // A language literal matches labels equal up to ASCII case, which share its key.
                (Matcher::Bytes { needle, .. }, None) if field == Field::Language => {
                    Requirement::Keys(vec![corfedo_shard::grams::language_key(needle.as_bytes())])
                }
                _ => Requirement::All,
            };
            let rule = match (&matcher, field) {
                (Matcher::Regex(regex), Field::Content) => {
                    regex_rule(regex.as_str(), regex_case, &requirement)
                }
                _ => UnitRule::Whole,
            };
            leaves.push(Leaf {
                field,
                matcher,
                kinds,
                requirement,
                rule,
            });
            Expr::Leaf(index)
        }
    }
}

fn name_matcher(m: &SymbolNameMatcher, prepared: &PreparedQuery) -> Matcher {
    match m {
        SymbolNameMatcher::Contains { text, case_mode } => Matcher::Bytes {
            needle: text.clone(),
            ci: None,
            case: case_mode.literal_sensitive(text),
            exact: false,
        },
        SymbolNameMatcher::Equals { text, case_mode } => Matcher::Bytes {
            needle: text.clone(),
            ci: None,
            case: case_mode.literal_sensitive(text),
            exact: true,
        },
        SymbolNameMatcher::Regex { pattern, case_mode } => Matcher::Regex(
            prepared.patterns().regexes[&(
                pattern.clone(),
                case_mode.regex_sensitive(pattern).expect("validated regex"),
            )]
                .clone(),
        ),
        SymbolNameMatcher::Words { words, phrase } => Matcher::Words {
            words: words.iter().map(|w| w.to_ascii_lowercase()).collect(),
            phrase: *phrase,
        },
    }
}

fn cost(e: &Expr, leaves: &[Leaf]) -> u8 {
    match e {
        Expr::All => 0,
        Expr::Not(e) => cost(e, leaves),
        // Membership in a set computed once per shard from token postings.
        Expr::Text(_) => 3,
        Expr::Leaf(i) => match leaves[*i].field {
            Field::Language | Field::Extension => 1,
            Field::Path | Field::Filename => 2,
            Field::SymbolName => 3,
            _ => 4,
        },
        Expr::And(c) | Expr::Or(c) => c.iter().map(|e| cost(e, leaves)).max().unwrap_or(0),
    }
}

/// The rule of a content regex built with case sensitivity `case`. The HIR is parsed with the
/// flags of the compiled regex, so its maximum length and newline test hold for its matches.
fn regex_rule(pattern: &str, case: bool, requirement: &Requirement) -> UnitRule {
    if !requirement
        .conjuncts()
        .iter()
        .any(|c| c.key_choices().is_some())
    {
        return UnitRule::Whole;
    }
    let Some(hir) = corfedo_query::parse_regex(pattern, case, false) else {
        return UnitRule::Whole;
    };
    if hir
        .properties()
        .maximum_len()
        .is_some_and(|len| len <= UNIT_TEXT_BYTES)
    {
        UnitRule::Bounded
    } else if !matches_newline(&hir) {
        UnitRule::Lines
    } else {
        UnitRule::Whole
    }
}

/// Whether a literal or class of `hir` contains `\n`; look-around assertions consume nothing.
fn matches_newline(hir: &regex_syntax::hir::Hir) -> bool {
    use regex_syntax::hir::{Class, HirKind};
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => false,
        HirKind::Literal(literal) => literal.0.contains(&b'\n'),
        HirKind::Class(Class::Unicode(class)) => class
            .ranges()
            .iter()
            .any(|r| r.start() <= '\n' && '\n' <= r.end()),
        HirKind::Class(Class::Bytes(class)) => class
            .ranges()
            .iter()
            .any(|r| r.start() <= b'\n' && b'\n' <= r.end()),
        HirKind::Repetition(repetition) => matches_newline(&repetition.sub),
        HirKind::Capture(capture) => matches_newline(&capture.sub),
        HirKind::Concat(children) | HirKind::Alternation(children) => {
            children.iter().any(matches_newline)
        }
    }
}
