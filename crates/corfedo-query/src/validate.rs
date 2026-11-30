use crate::{Field, FilterAst, SearchAst, SymbolNameMatcher};

pub const MAX_AST_DEPTH: usize = 16;
pub const MAX_AST_NODES: usize = 1024;
pub const MAX_TEXT_BYTES: usize = 1024;
/// Bytes of one text node's text.
pub const MAX_TEXT_NODE_BYTES: usize = 16 * 1024;
pub const MAX_QUERY_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_PATTERN_BYTES: usize = 256;
pub const MAX_COMPILED_PATTERNS: usize = 64;
pub const MAX_REGEX_PROGRAM_BYTES: usize = 256 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ValidateError {
    #[error("query exceeds maximum depth")]
    TooDeep,
    #[error("query exceeds maximum node count")]
    TooManyNodes,
    #[error("query exceeds compiled pattern count")]
    TooManyPatterns,
    #[error("query exceeds total text byte limit")]
    TooMuchText,
    #[error("empty conjunction or disjunction")]
    EmptyGroup,
    #[error("NOT requires a positive sibling in AND")]
    UnanchoredNot,
    #[error("empty query leaf")]
    EmptyLeaf,
    #[error("query leaf exceeds byte limit")]
    TooLong,
    #[error("invalid or excessive regex")]
    InvalidRegex,
    #[error("invalid glob")]
    InvalidGlob,
    #[error("operation is unsupported for this field")]
    UnsupportedField,
    #[error("name words require 1 to 16 words")]
    TooManyWords,
    #[error("query has no terms")]
    NoTerms,
    #[error("query exceeds term limits")]
    TooManyTerms,
}

/// Validates shape iteratively before compiling any patterns. Depth counts every
/// node, including NOT. Negation is allowed only directly inside a positive AND.
#[derive(Debug, Clone, Default)]
pub struct CompiledPatterns {
    pub regexes: std::collections::BTreeMap<(String, bool), regex::bytes::Regex>,
    pub globs: std::collections::BTreeMap<String, globset::GlobMatcher>,
}

/// Whether [`crate::PreparedQuery::new`] accepts the tree.
pub fn validate(ast: &SearchAst) -> Result<(), ValidateError> {
    crate::PreparedQuery::new(ast.clone()).map(|_| ())
}

/// The checks of a tree within its [`shape`] bounds: patterns compile within their limits, groups
/// are not empty and a negation has a positive sibling.
pub(crate) fn validate_patterns(ast: &SearchAst) -> Result<CompiledPatterns, ValidateError> {
    let mut patterns = CompiledPatterns::default();
    let mut stack = vec![(ast, false)];
    let mut pattern_keys = std::collections::BTreeSet::new();
    while let Some((node, allow_not)) = stack.pop() {
        match node {
            SearchAst::Regex {
                pattern, case_mode, ..
            } => {
                pattern_keys.insert((pattern.as_str(), case_mode.regex_sensitive(pattern)?, false));
            }
            SearchAst::Filter(FilterAst::PathRegex(pattern)) => {
                pattern_keys.insert((pattern.as_str(), true, false));
            }
            SearchAst::Filter(FilterAst::PathGlob(pattern)) => {
                pattern_keys.insert((pattern.as_str(), true, true));
            }
            SearchAst::Filter(
                FilterAst::SymbolName(SymbolNameMatcher::Regex { pattern, case_mode })
                | FilterAst::Symbol {
                    name: SymbolNameMatcher::Regex { pattern, case_mode },
                    ..
                },
            ) => {
                pattern_keys.insert((pattern.as_str(), case_mode.regex_sensitive(pattern)?, false));
            }
            _ => {}
        }
        if pattern_keys.len() > MAX_COMPILED_PATTERNS {
            return Err(ValidateError::TooManyPatterns);
        }
        match node {
            SearchAst::And(children) | SearchAst::Or(children) => {
                if children.is_empty() {
                    return Err(ValidateError::EmptyGroup);
                }
                let anchored = matches!(node, SearchAst::And(_))
                    && children.iter().any(|c| !matches!(c, SearchAst::Not(_)));
                stack.extend(children.iter().map(|c| (c, anchored)));
            }
            SearchAst::Not(inner) => {
                if !allow_not {
                    return Err(ValidateError::UnanchoredNot);
                }
                stack.push((inner, false));
            }
            _ => {}
        }
    }
    let mut stack = vec![ast];
    while let Some(node) = stack.pop() {
        match node {
            SearchAst::MatchAll | SearchAst::Literal { .. } | SearchAst::Text { .. } => {}
            SearchAst::And(children) | SearchAst::Or(children) => stack.extend(children),
            SearchAst::Not(inner) => stack.push(inner),
            SearchAst::Regex {
                pattern,
                field,
                case_mode,
            } => {
                if matches!(field, Some(Field::Extension | Field::Language)) {
                    return Err(ValidateError::UnsupportedField);
                }
                patterns.compile_regex(pattern, case_mode.regex_sensitive(pattern)?)?;
            }
            SearchAst::Filter(filter) => match filter {
                FilterAst::PathContains(_) | FilterAst::Language(_) | FilterAst::SymbolKind(_) => {}
                FilterAst::PathGlob(s) => {
                    let glob = globset::GlobBuilder::new(s)
                        .literal_separator(true)
                        .build()
                        .map_err(|_| ValidateError::InvalidGlob)?;
                    patterns
                        .globs
                        .entry(s.clone())
                        .or_insert_with(|| glob.compile_matcher());
                }
                FilterAst::PathRegex(s) => patterns.compile_regex(s, true)?,
                FilterAst::SymbolName(m) | FilterAst::Symbol { name: m, .. } => match m {
                    SymbolNameMatcher::Contains { .. } | SymbolNameMatcher::Equals { .. } => {}
                    SymbolNameMatcher::Regex { pattern, case_mode } => {
                        patterns.compile_regex(pattern, case_mode.regex_sensitive(pattern)?)?
                    }
                    SymbolNameMatcher::Words { words, .. } => {
                        if words.is_empty() || words.len() > crate::MAX_NAME_WORDS {
                            return Err(ValidateError::TooManyWords);
                        }
                    }
                },
            },
        }
    }
    Ok(patterns)
}

/// The shape bounds of a tree as sent: depth, node count, the bytes of each leaf and the text
/// bytes in total.
pub(crate) fn shape(ast: &SearchAst) -> Result<(), ValidateError> {
    let mut stack = vec![(ast, 1)];
    let mut nodes = 0;
    let mut text_bytes = 0;
    while let Some((node, depth)) = stack.pop() {
        nodes += 1;
        if nodes > MAX_AST_NODES {
            return Err(ValidateError::TooManyNodes);
        }
        if depth > MAX_AST_DEPTH {
            return Err(ValidateError::TooDeep);
        }
        text_bytes += leaf_text_bytes(node);
        if text_bytes > MAX_QUERY_TEXT_BYTES {
            return Err(ValidateError::TooMuchText);
        }
        leaf_bounds(node)?;
        match node {
            SearchAst::And(children) | SearchAst::Or(children) => {
                // Check pending work before allocation; a broad group cannot grow the stack without bound.
                if nodes + stack.len() + children.len() > MAX_AST_NODES {
                    return Err(ValidateError::TooManyNodes);
                }
                stack.extend(children.iter().map(|c| (c, depth + 1)));
            }
            SearchAst::Not(inner) => stack.push((inner, depth + 1)),
            _ => {}
        }
    }
    Ok(())
}

/// The byte bounds of a leaf's texts and patterns; a text node may be empty, other texts not.
fn leaf_bounds(node: &SearchAst) -> Result<(), ValidateError> {
    match node {
        SearchAst::Text { text } if text.len() > MAX_TEXT_NODE_BYTES => Err(ValidateError::TooLong),
        SearchAst::Literal { text, .. } => bounded(text, MAX_TEXT_BYTES),
        SearchAst::Regex { pattern, .. } => bounded(pattern, MAX_PATTERN_BYTES),
        SearchAst::Filter(f) => match f {
            FilterAst::PathContains(s) | FilterAst::Language(s) => bounded(s, MAX_TEXT_BYTES),
            FilterAst::PathGlob(s) | FilterAst::PathRegex(s) => bounded(s, MAX_PATTERN_BYTES),
            FilterAst::SymbolName(m) | FilterAst::Symbol { name: m, .. } => match m {
                SymbolNameMatcher::Contains { text, .. }
                | SymbolNameMatcher::Equals { text, .. } => bounded(text, MAX_TEXT_BYTES),
                SymbolNameMatcher::Regex { pattern, .. } => bounded(pattern, MAX_PATTERN_BYTES),
                SymbolNameMatcher::Words { words, .. } => words
                    .iter()
                    .try_for_each(|word| bounded(word, MAX_TEXT_BYTES)),
            },
            FilterAst::SymbolKind(_) => Ok(()),
        },
        _ => Ok(()),
    }
}

/// The bytes of a leaf's texts and patterns that count in [`MAX_QUERY_TEXT_BYTES`].
fn leaf_text_bytes(node: &SearchAst) -> usize {
    match node {
        SearchAst::Literal { text, .. } | SearchAst::Text { text } => text.len(),
        SearchAst::Regex { pattern, .. } => pattern.len(),
        SearchAst::Filter(f) => match f {
            FilterAst::PathContains(s)
            | FilterAst::PathGlob(s)
            | FilterAst::PathRegex(s)
            | FilterAst::Language(s) => s.len(),
            FilterAst::SymbolName(m) | FilterAst::Symbol { name: m, .. } => match m {
                SymbolNameMatcher::Contains { text, .. }
                | SymbolNameMatcher::Equals { text, .. } => text.len(),
                SymbolNameMatcher::Regex { pattern, .. } => pattern.len(),
                SymbolNameMatcher::Words { words, .. } => words.iter().map(String::len).sum(),
            },
            FilterAst::SymbolKind(_) => 0,
        },
        _ => 0,
    }
}

fn bounded(text: &str, max: usize) -> Result<(), ValidateError> {
    if text.is_empty() {
        return Err(ValidateError::EmptyLeaf);
    }
    if text.len() > max {
        return Err(ValidateError::TooLong);
    }
    Ok(())
}

/// `^` and `$` of a compiled regex match at line boundaries.
const REGEX_MULTI_LINE: bool = true;
const REGEX_NEST_LIMIT: u32 = 32;

/// Parses `pattern` with the syntax flags of the `regex::bytes::Regex` that validation
/// compiles for it with `case_sensitive`, so properties of the HIR, such as its maximum
/// length or whether it can match `\n`, hold for the compiled regex's matches. Validation
/// passes `utf8` true to reject patterns that can match invalid UTF-8; analysis of a
/// compiled regex passes false, as `regex::bytes` parses. `None` when the pattern is invalid
/// under these flags.
pub fn parse_regex(
    pattern: &str,
    case_sensitive: bool,
    utf8: bool,
) -> Option<regex_syntax::hir::Hir> {
    regex_syntax::ParserBuilder::new()
        .utf8(utf8)
        .case_insensitive(!case_sensitive)
        .multi_line(REGEX_MULTI_LINE)
        .nest_limit(REGEX_NEST_LIMIT)
        .build()
        .parse(pattern)
        .ok()
}

impl CompiledPatterns {
    fn compile_regex(&mut self, pattern: &str, case_sensitive: bool) -> Result<(), ValidateError> {
        bounded(pattern, MAX_PATTERN_BYTES)?;
        let key = (pattern.to_owned(), case_sensitive);
        if let std::collections::btree_map::Entry::Vacant(entry) = self.regexes.entry(key) {
            parse_regex(pattern, case_sensitive, true).ok_or(ValidateError::InvalidRegex)?;
            let compiled = regex::bytes::RegexBuilder::new(pattern)
                .case_insensitive(!case_sensitive)
                .multi_line(REGEX_MULTI_LINE)
                .size_limit(MAX_REGEX_PROGRAM_BYTES)
                .nest_limit(REGEX_NEST_LIMIT)
                .build()
                .map_err(|_| ValidateError::InvalidRegex)?;
            entry.insert(compiled);
        }
        Ok(())
    }
}

/// Smart case examines regex literals and class ranges, excluding syntax names.
pub(crate) fn regex_smart_case(pattern: &str) -> Result<bool, ValidateError> {
    bounded(pattern, MAX_PATTERN_BYTES)?;
    use regex_syntax::ast::{Ast, ClassSet, ClassSetItem};
    fn item(i: &ClassSetItem) -> bool {
        match i {
            ClassSetItem::Literal(l) => l.c.is_ascii_uppercase(),
            ClassSetItem::Range(r) => r.start.c <= 'Z' && r.end.c >= 'A',
            ClassSetItem::Bracketed(c) => set(&c.kind),
            ClassSetItem::Union(u) => u.items.iter().any(item),
            _ => false,
        }
    }

    fn set(s: &ClassSet) -> bool {
        match s {
            ClassSet::Item(i) => item(i),
            ClassSet::BinaryOp(b) => set(&b.lhs) || set(&b.rhs),
        }
    }

    fn upper(a: &Ast) -> bool {
        match a {
            Ast::Literal(l) => l.c.is_ascii_uppercase(),
            Ast::ClassBracketed(c) => set(&c.kind),
            Ast::Repetition(r) => upper(&r.ast),
            Ast::Group(g) => upper(&g.ast),
            Ast::Alternation(a) => a.asts.iter().any(upper),
            Ast::Concat(c) => c.asts.iter().any(upper),
            _ => false,
        }
    }
    let ast = regex_syntax::ast::parse::ParserBuilder::new()
        .nest_limit(32)
        .build()
        .parse(pattern)
        .map_err(|_| ValidateError::InvalidRegex)?;
    Ok(upper(&ast))
}
