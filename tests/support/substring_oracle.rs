//! Exhaustive fixture oracle: original bytes and file-level predicates, without index evidence.
use corfedo_query::{CaseMode, Field, FilterAst, SearchAst, SymbolKind, SymbolNameMatcher};
#[derive(Debug, Clone)]
pub struct OracleFile {
    pub path: String,
    pub content: String,
    pub language: String,
    /// Declarations by name and kind; each spans the whole content and is named at its first
    /// character.
    pub symbols: Vec<(String, SymbolKind)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OracleMatch {
    pub matched: bool,
    pub ranges: Option<Vec<(u64, u64)>>,
}

fn sensitive(mode: CaseMode, text: &str) -> bool {
    mode == CaseMode::Yes
        || (mode == CaseMode::Auto && text.as_bytes().iter().any(|b| b.is_ascii_uppercase()))
}

pub fn literal_ranges(source: &str, needle: &str, case: bool) -> Vec<(u64, u64)> {
    assert!(!needle.is_empty());
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle.len() <= source.len() {
        let part = &source.as_bytes()[i..i + needle.len()];
        if (case && part == needle.as_bytes())
            || (!case && part.eq_ignore_ascii_case(needle.as_bytes()))
        {
            out.push((i as u64, (i + needle.len()) as u64));
            i += needle.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Whether a regex's Auto case mode is sensitive: a parsed literal or class holds an ASCII
/// uppercase letter.
pub fn regex_uppercase(pattern: &str) -> bool {
    use regex_syntax::ast::Ast;
    let tree = regex_syntax::ast::parse::Parser::new()
        .parse(pattern)
        .unwrap();
    let mut work = vec![&tree];
    while let Some(node) = work.pop() {
        match node {
            Ast::Literal(l) if l.c.is_ascii_uppercase() => return true,
            Ast::ClassBracketed(c) if class_uppercase(&c.kind) => return true,
            Ast::Concat(c) => work.extend(&c.asts),
            Ast::Alternation(a) => work.extend(&a.asts),
            Ast::Group(g) => work.push(&g.ast),
            Ast::Repetition(r) => work.push(&r.ast),
            _ => {}
        }
    }
    false
}

fn class_uppercase(set: &regex_syntax::ast::ClassSet) -> bool {
    use regex_syntax::ast::{ClassSet, ClassSetItem};
    return match set {
        ClassSet::BinaryOp(b) => class_uppercase(&b.lhs) || class_uppercase(&b.rhs),
        ClassSet::Item(i) => item_uppercase(i),
    };

    fn item_uppercase(item: &ClassSetItem) -> bool {
        match item {
            ClassSetItem::Literal(l) => l.c.is_ascii_uppercase(),
            ClassSetItem::Range(r) => ('A'..='Z').any(|c| r.start.c <= c && c <= r.end.c),
            ClassSetItem::Bracketed(c) => class_uppercase(&c.kind),
            ClassSetItem::Union(u) => u.items.iter().any(item_uppercase),
            _ => false,
        }
    }
}

fn regex_ranges(source: &str, pattern: &str, mode: CaseMode) -> Vec<(u64, u64)> {
    // Parse independently of the production case resolver and candidate extractor.
    regex::RegexBuilder::new(pattern)
        .case_insensitive(
            !(mode == CaseMode::Yes || mode == CaseMode::Auto && regex_uppercase(pattern)),
        )
        .multi_line(true)
        .build()
        .unwrap()
        .find_iter(source)
        .map(|m| (m.start() as u64, m.end() as u64))
        .collect()
}

fn normalize(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.retain(|(s, e)| s < e);
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = out.last_mut().filter(|last| s < last.1) {
            last.1 = last.1.max(e);
        } else {
            out.push((s, e));
        }
    }
    out
}

/// The highlighted range of a declaration spanning `content`: its stored name range, which the
/// fixtures set to the declaration's first character.
fn declaration_name(content: &str) -> Option<(u64, u64)> {
    content.chars().next().map(|c| (0, c.len_utf8() as u64))
}

/// Names of the declarations `matches` accepts, as content ranges when there are any.
fn symbol_match(file: &OracleFile, matches: impl Fn(&str, SymbolKind) -> bool) -> OracleMatch {
    let names: Vec<_> = file
        .symbols
        .iter()
        .filter(|(name, kind)| matches(name, *kind))
        .map(|_| declaration_name(&file.content))
        .collect();
    let ranges: Vec<_> = names.iter().flatten().copied().collect();
    OracleMatch {
        matched: !names.is_empty(),
        ranges: (!ranges.is_empty()).then(|| normalize(ranges)),
    }
}

fn combine(children: &[SearchAst], file: &OracleFile, and: bool) -> OracleMatch {
    let matches: Vec<_> = children.iter().map(|c| evaluate(c, file)).collect();
    let matched = if and {
        matches.iter().all(|m| m.matched)
    } else {
        matches.iter().any(|m| m.matched)
    };
    if !matched {
        return OracleMatch::default();
    }
    let content = matches.iter().any(|m| m.matched && m.ranges.is_some());
    let ranges = content.then(|| {
        normalize(
            matches
                .into_iter()
                .filter(|m| m.matched)
                .flat_map(|m| m.ranges.unwrap_or_default())
                .collect(),
        )
    });
    OracleMatch { matched, ranges }
}

pub fn evaluate(ast: &SearchAst, file: &OracleFile) -> OracleMatch {
    match ast {
        SearchAst::MatchAll => OracleMatch {
            matched: true,
            ranges: None,
        },
        SearchAst::And(c) => combine(c, file, true),
        SearchAst::Or(c) => combine(c, file, false),
        SearchAst::Not(c) => OracleMatch {
            matched: !evaluate(c, file).matched,
            ranges: None,
        },
        SearchAst::Literal {
            text,
            field,
            case_mode,
        } => {
            let field = field.unwrap_or(Field::Content);
            let case = sensitive(*case_mode, text);
            if field == Field::SymbolName {
                return symbol_match(file, |n, _| !literal_ranges(n, text, case).is_empty());
            }
            let source = match field {
                Field::Content => &file.content,
                Field::Path => &file.path,
                Field::Filename => file.path.rsplit('/').next().unwrap(),
                Field::Extension => file
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .rsplit_once('.')
                    .map_or("", |(_, e)| e),
                Field::Language => &file.language,
                Field::SymbolName => unreachable!(),
            };
            let ranges = literal_ranges(source, text, case);
            let matched = if matches!(field, Field::Extension | Field::Language) {
                source.eq_ignore_ascii_case(text)
            } else {
                !ranges.is_empty()
            };
            OracleMatch {
                matched,
                ranges: (matched && field == Field::Content).then_some(ranges),
            }
        }
        SearchAst::Regex {
            pattern,
            field,
            case_mode,
        } => {
            let field = field.unwrap_or(Field::Content);
            if field == Field::SymbolName {
                return symbol_match(file, |n, _| {
                    !regex_ranges(n, pattern, *case_mode).is_empty()
                });
            }
            let source = match field {
                Field::Content => &file.content,
                Field::Path => &file.path,
                Field::Filename => file.path.rsplit('/').next().unwrap(),
                _ => panic!("unsupported fixture regex"),
            };
            let ranges = regex_ranges(source, pattern, *case_mode);
            let matched = !ranges.is_empty();
            OracleMatch {
                matched,
                ranges: (matched && field == Field::Content).then(|| normalize(ranges)),
            }
        }
        SearchAst::Filter(FilterAst::SymbolName(m)) => {
            symbol_match(file, |name, _| name_matches(m, name))
        }
        SearchAst::Filter(FilterAst::Symbol { name: m, kinds }) => {
            symbol_match(file, |name, kind| {
                kinds.contains(kind) && name_matches(m, name)
            })
        }
        SearchAst::Filter(f) => {
            let matched = match f {
                FilterAst::PathContains(s) => file.path.contains(s),
                FilterAst::PathRegex(s) => !regex_ranges(&file.path, s, CaseMode::Yes).is_empty(),
                FilterAst::PathGlob(s) => globset::GlobBuilder::new(s)
                    .literal_separator(true)
                    .build()
                    .unwrap()
                    .compile_matcher()
                    .is_match(&file.path),
                FilterAst::Language(s) => file.language.eq_ignore_ascii_case(s),
                FilterAst::SymbolKind(k) => file.symbols.iter().any(|(_, kind)| kind == k),
                FilterAst::SymbolName(_) | FilterAst::Symbol { .. } => unreachable!(),
            };
            OracleMatch {
                matched,
                ranges: None,
            }
        }
        SearchAst::Text { .. } => unreachable!("the planner rejects text nodes"),
    }
}

fn name_matches(m: &SymbolNameMatcher, name: &str) -> bool {
    match m {
        SymbolNameMatcher::Contains { text, case_mode } => {
            !literal_ranges(name, text, sensitive(*case_mode, text)).is_empty()
        }
        SymbolNameMatcher::Equals { text, case_mode } => {
            if sensitive(*case_mode, text) {
                name == text
            } else {
                name.eq_ignore_ascii_case(text)
            }
        }
        SymbolNameMatcher::Regex { pattern, case_mode } => {
            !regex_ranges(name, pattern, *case_mode).is_empty()
        }
        SymbolNameMatcher::Words { words, phrase } => {
            corfedo_query::name_words(name.as_bytes(), words, *phrase, &mut 0)
        }
    }
}
