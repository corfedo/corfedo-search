use corfedo_query::analysis::{
    MAX_TERM_BYTES, MAX_TERMS, Term, TermKind, TermRole, TraitPreference,
};
use corfedo_query::*;

fn text(s: &str) -> SearchAst {
    SearchAst::Text { text: s.into() }
}

fn not(ast: SearchAst) -> SearchAst {
    SearchAst::Not(Box::new(ast))
}

fn phrase(s: &str, field: Option<Field>) -> SearchAst {
    SearchAst::Literal {
        text: s.into(),
        field,
        case_mode: CaseMode::Auto,
    }
}

fn term(kind: TermKind, role: TermRole, text: &str, variants: &[&str]) -> Term {
    Term {
        text: text.into(),
        kind,
        role,
        variants: variants.iter().map(|v| v.to_string()).collect(),
    }
}

fn word(text: &str) -> Term {
    term(TermKind::Word, TermRole::Topic, text, &[])
}

fn symbol(text: &str) -> Term {
    term(TermKind::Symbol, TermRole::Topic, text, &[])
}

fn ranking(ast: SearchAst) -> Vec<Term> {
    PreparedQuery::new(ast).unwrap().ranking_terms().to_vec()
}

#[test]
fn a_negated_text_node_without_terms_leaves_the_tree() {
    let query = PreparedQuery::new(SearchAst::And(vec![text("foo"), not(text("the"))])).unwrap();
    assert_eq!(query.ast(), &text("foo"));
    assert_eq!(query, PreparedQuery::new(text("foo")).unwrap());
}

#[test]
fn removed_texts_are_the_unsearched_texts_in_tree_order_once_each() {
    let query = PreparedQuery::new(SearchAst::And(vec![
        SearchAst::Filter(FilterAst::Language("rust".into())),
        text("fn"),
        SearchAst::Or(vec![text("the of"), text("retry fn")]),
        not(text("is")),
        text("fn"),
    ]))
    .unwrap();
    assert_eq!(query.unsearched_texts(), ["fn", "the of", "is"]);
    // A text node with terms is searched, whatever words it drops.
    assert!(
        PreparedQuery::new(text("where is the retry"))
            .unwrap()
            .unsearched_texts()
            .is_empty()
    );
    assert!(
        PreparedQuery::new(SearchAst::MatchAll)
            .unwrap()
            .unsearched_texts()
            .is_empty()
    );
}

#[test]
fn groups_left_with_one_child_are_that_child() {
    let query = PreparedQuery::new(SearchAst::And(vec![
        phrase("retry", None),
        SearchAst::Or(vec![text("where is it"), text("budget")]),
    ]))
    .unwrap();
    assert_eq!(
        query.ast(),
        &SearchAst::And(vec![phrase("retry", Some(Field::Content)), text("budget")])
    );
}

#[test]
fn a_tree_removed_entirely_is_invalid() {
    for ast in [
        text("the"),
        text(""),
        text("where is it?"),
        SearchAst::Or(vec![
            text("how"),
            SearchAst::And(vec![text("is"), not(text("x"))]),
        ]),
    ] {
        assert_eq!(PreparedQuery::new(ast), Err(ValidateError::NoTerms));
    }
}

#[test]
fn match_all_as_sent_stays() {
    let query = PreparedQuery::new(SearchAst::MatchAll).unwrap();
    assert!(query.ranking_terms().is_empty());
    assert_eq!(
        PreparedQuery::new(SearchAst::And(vec![SearchAst::MatchAll, text("the")]))
            .unwrap()
            .ast(),
        &SearchAst::MatchAll
    );
}

#[test]
fn checks_run_on_the_remaining_tree() {
    // Removing `the` leaves the negation without a positive sibling.
    assert_eq!(
        PreparedQuery::new(SearchAst::And(vec![text("the"), not(text("retry"))])),
        Err(ValidateError::UnanchoredNot)
    );
    // An empty group as sent stays invalid.
    assert_eq!(
        PreparedQuery::new(SearchAst::And(vec![text("retry"), SearchAst::And(vec![])])),
        Err(ValidateError::EmptyGroup)
    );
}

#[test]
fn shape_bounds_apply_to_the_tree_as_sent() {
    let mut ast = text("the");
    for _ in 1..MAX_AST_DEPTH {
        ast = SearchAst::And(vec![ast]);
    }
    assert_eq!(
        PreparedQuery::new(SearchAst::And(vec![text("retry"), ast])),
        Err(ValidateError::TooDeep)
    );
    let padded = |len: usize| text(&format!("retry{}", " ".repeat(len - 5)));
    assert!(PreparedQuery::new(padded(MAX_TEXT_NODE_BYTES)).is_ok());
    assert_eq!(
        PreparedQuery::new(padded(MAX_TEXT_NODE_BYTES + 1)),
        Err(ValidateError::TooLong)
    );
    let full = vec![padded(MAX_TEXT_NODE_BYTES); MAX_QUERY_TEXT_BYTES / MAX_TEXT_NODE_BYTES];
    assert!(PreparedQuery::new(SearchAst::Or(full.clone())).is_ok());
    assert_eq!(
        PreparedQuery::new(SearchAst::Or([full, vec![text("x")]].concat())),
        Err(ValidateError::TooMuchText)
    );
}

#[test]
fn text_nodes_hold_their_terms_negated_or_not() {
    let query = PreparedQuery::new(SearchAst::And(vec![
        text("retry budget"),
        not(text("unit tests")),
    ]))
    .unwrap();
    assert_eq!(
        query.text_terms("retry budget"),
        [word("retry"), word("budget")]
    );
    assert_eq!(
        query.text_terms("unit tests"),
        [
            word("unit"),
            term(TermKind::Word, TermRole::Topic, "tests", &["test"])
        ]
    );
    assert!(query.text_terms("retry").is_empty());
}

#[test]
fn negated_text_nodes_do_not_rank() {
    let query = PreparedQuery::new(SearchAst::And(vec![
        text("retry budget"),
        not(text("unit tests")),
    ]))
    .unwrap();
    assert_eq!(query.ranking_terms(), [word("budget"), word("retry")]);
    assert_eq!(query.module_text(), "retry budget");
    assert_eq!(query.trait_preference(), TraitPreference::default());
}

#[test]
fn ranking_terms_are_distinct_by_text_and_kind_with_their_greatest_role() {
    let terms = ranking(SearchAst::Or(vec![
        text("retry handling"),
        text("handling logic"),
        text("`retry`"),
        text("Cache::evict"),
    ]));
    assert_eq!(
        terms,
        [
            term(TermKind::Word, TermRole::Topic, "handling", &["handl"]),
            word("logic"),
            word("retry"),
            symbol("Cache"),
            symbol("evict"),
            symbol("retry"),
        ]
    );
    // A term that is only a request term keeps the request role.
    assert_eq!(
        ranking(text("retry handling")),
        [
            term(TermKind::Word, TermRole::Request, "handling", &["handl"]),
            word("retry"),
        ]
    );
}

#[test]
fn module_text_follows_the_tree_as_sent() {
    let nodes = [
        text("token cache"),
        phrase("x", None),
        not(text("eviction")),
        text("where is the jwt"),
    ];
    let query = PreparedQuery::new(SearchAst::And(nodes.to_vec())).unwrap();
    assert_eq!(query.module_text(), "token cache jwt");
    let reversed = PreparedQuery::new(SearchAst::And(nodes.into_iter().rev().collect())).unwrap();
    assert_eq!(reversed.module_text(), "jwt token cache");
    assert_eq!(reversed.ast(), query.ast());
}

#[test]
fn identifier_phrases_follow_the_text_nodes_in_the_module_text() {
    let module = |ast| PreparedQuery::new(ast).unwrap().module_text().to_owned();
    assert_eq!(
        module(SearchAst::And(vec![
            phrase("parse_header", None),
            text("retry"),
            phrase("Cache::evict", Some(Field::Content)),
            text("token cache"),
        ])),
        "retry token cache parse_header Cache::evict"
    );
    assert_eq!(
        module(SearchAst::And(vec![
            phrase("JwtValidator.validate", None),
            phrase("parse_header", None),
        ])),
        "JwtValidator.validate parse_header"
    );
    assert_eq!(
        module(SearchAst::Or(vec![
            phrase("ColorDecoder", None),
            phrase("ImageReader", None)
        ])),
        "ColorDecoder ImageReader"
    );
}

#[test]
fn a_module_text_needs_two_contributors() {
    let module = |ast| PreparedQuery::new(ast).unwrap().module_text().to_owned();
    // One word or one identifier phrase, whatever its tokens.
    for ast in [
        text("retry"),
        text("ColorDecoder"),
        text("etcd's"),
        phrase("parse_header", None),
    ] {
        assert_eq!(module(ast), "");
    }
    // Two words, or a word and an identifier phrase.
    assert_eq!(module(text("color decoder")), "color decoder");
    assert_eq!(module(text("fn round_us")), "fn round us");
    assert_eq!(
        module(SearchAst::And(vec![
            text("retry"),
            phrase("parse_header", None)
        ])),
        "retry parse_header"
    );
    // A negated word or phrase, and a phrase that is not an identifier, do not count.
    for ast in [
        SearchAst::And(vec![text("retry"), not(text("budget"))]),
        SearchAst::And(vec![text("retry"), not(phrase("parse_header", None))]),
        SearchAst::And(vec![text("retry"), phrase("retry budget", None)]),
        SearchAst::And(vec![
            text("retry"),
            phrase("parse_header", Some(Field::Path)),
        ]),
    ] {
        assert_eq!(module(ast), "");
    }
    // Filler and request words count only when the analyzer keeps them.
    assert_eq!(module(text("where is the retry")), "");
    assert_eq!(module(text("retry handling")), "");
    assert_eq!(module(text("handling logic")), "handling logic");
}

#[test]
fn a_query_without_ranking_terms_has_no_module_text() {
    // `ab cd` gives module tokens but no terms; the path literal keeps the query valid.
    let query = PreparedQuery::new(SearchAst::And(vec![
        text("ab cd"),
        phrase("src", Some(Field::Path)),
    ]))
    .unwrap();
    assert!(query.ranking_terms().is_empty());
    assert_eq!(query.ast(), &phrase("src", Some(Field::Path)));
    assert_eq!(query.module_text(), "");
}

#[test]
fn trait_preference_comes_from_text_nodes_outside_a_negation() {
    let preference = |ast| PreparedQuery::new(ast).unwrap().trait_preference();
    assert_eq!(
        preference(SearchAst::Or(vec![
            text("unit tests"),
            text("ef migrations")
        ])),
        TraitPreference {
            tests: true,
            generated: true
        }
    );
    assert_eq!(
        preference(SearchAst::And(vec![text("retry"), not(text("unit tests"))])),
        TraitPreference::default()
    );
}

#[test]
fn identifier_phrases_give_symbol_terms_that_rank_only() {
    let query = PreparedQuery::new(SearchAst::And(vec![
        text("reject"),
        phrase("JwtValidator.validate", None),
        phrase("parse_header", Some(Field::Content)),
        not(phrase("HeaderMap", None)),
    ]))
    .unwrap();
    assert_eq!(
        query.ranking_terms(),
        [
            word("reject"),
            symbol("JwtValidator"),
            symbol("parse_header"),
            symbol("validate"),
        ]
    );
    assert!(query.text_terms("JwtValidator.validate").is_empty());
    assert_eq!(
        query.module_text(),
        "reject JwtValidator.validate parse_header"
    );
    // Phrases that are not one identifier or qualified name, phrases on other fields, and
    // names without a part of three bytes give no terms.
    for ast in [
        phrase("retry budget", None),
        phrase("parse_header(", None),
        phrase("parse_header", Some(Field::Path)),
        phrase("io", None),
        phrase("io.Reader", None),
    ] {
        let expected: &[Term] = match &ast {
            SearchAst::Literal {
                text, field: None, ..
            } if text == "io.Reader" => &[symbol("Reader")],
            _ => &[],
        };
        assert_eq!(ranking(ast), expected);
    }
}

#[test]
fn term_limits_count_every_text_node_and_identifier_phrase() {
    let symbols = |range: std::ops::Range<usize>| {
        range
            .map(|i| format!("s{i:03}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        PreparedQuery::new(text(&symbols(0..MAX_TERMS)))
            .unwrap()
            .ranking_terms()
            .len(),
        MAX_TERMS
    );
    assert_eq!(
        PreparedQuery::new(text(&symbols(0..MAX_TERMS + 1))),
        Err(ValidateError::TooManyTerms)
    );
    // Negated nodes and identifier phrases count too.
    for extra in [not(text("s999")), phrase("s999", None)] {
        assert_eq!(
            PreparedQuery::new(SearchAst::And(vec![text(&symbols(0..MAX_TERMS)), extra])),
            Err(ValidateError::TooManyTerms)
        );
    }
    // Bytes of texts and variants: `bb_b_…_b` is one symbol of that length, `tokens` gives 6
    // bytes of text and 5 of its stem.
    let long = |bytes: usize| text(&format!("bb{}", "_b".repeat((bytes - 2) / 2)));
    assert!(PreparedQuery::new(long(MAX_TERM_BYTES)).is_ok());
    assert_eq!(
        PreparedQuery::new(SearchAst::And(vec![long(MAX_TERM_BYTES), text("ab_")])),
        Err(ValidateError::TooManyTerms)
    );
    assert!(
        PreparedQuery::new(SearchAst::And(vec![
            long(MAX_TERM_BYTES - 12),
            text("tokens")
        ]))
        .is_ok()
    );
    assert_eq!(
        PreparedQuery::new(SearchAst::And(vec![
            long(MAX_TERM_BYTES - 10),
            text("tokens")
        ])),
        Err(ValidateError::TooManyTerms)
    );
}

#[test]
fn a_text_node_keeps_its_text_as_sent() {
    let tree = |ast| PreparedQuery::new(ast).unwrap().ast().clone();
    assert_ne!(tree(text("retry budget")), tree(text("retry  budget")));
    assert_ne!(tree(text("retry")), tree(phrase("retry", None)));
    assert_eq!(tree(text("retry")), text("retry"));
}

#[test]
fn a_group_with_one_child_is_that_child() {
    let anchor = phrase("anchor", None);
    let collapsed = SearchAst::And(vec![
        anchor.clone(),
        SearchAst::Or(vec![SearchAst::Or(vec![not(text("retry")), text("the")])]),
    ]);
    let expected = SearchAst::And(vec![anchor, not(text("retry"))]);
    assert_eq!(validate(&collapsed), Ok(()));
    assert_eq!(
        PreparedQuery::new(collapsed).unwrap(),
        PreparedQuery::new(expected).unwrap()
    );
}

#[test]
fn validate_decides_as_preparation_does() {
    assert_eq!(validate(&text("the")), Err(ValidateError::NoTerms));
    assert_eq!(
        validate(&SearchAst::And(vec![text("the"), not(text("retry"))])),
        Err(ValidateError::UnanchoredNot)
    );
    assert_eq!(
        validate(&SearchAst::And(vec![phrase("x", None), not(text("the"))])),
        Ok(())
    );
    let symbols = (0..=MAX_TERMS)
        .map(|i| format!("s{i:03}"))
        .collect::<Vec<_>>();
    assert_eq!(
        validate(&text(&symbols.join(" "))),
        Err(ValidateError::TooManyTerms)
    );
}

#[test]
fn leaf_byte_limits_apply_before_analysis() {
    // An oversized literal fails as too long, not with the term limit its sibling exceeds.
    let symbols = (0..=MAX_TERMS)
        .map(|i| format!("s{i:03}"))
        .collect::<Vec<_>>();
    for leaf in [
        phrase(&"x".repeat(MAX_TEXT_BYTES + 1), None),
        SearchAst::Regex {
            pattern: "x".repeat(MAX_PATTERN_BYTES + 1),
            field: None,
            case_mode: CaseMode::Yes,
        },
    ] {
        assert_eq!(
            PreparedQuery::new(SearchAst::And(vec![text(&symbols.join(" ")), leaf])),
            Err(ValidateError::TooLong)
        );
    }
}
