use corfedo_query::*;
fn literal(s: &str) -> SearchAst {
    SearchAst::Literal {
        text: s.into(),
        field: None,
        case_mode: corfedo_query::CaseMode::No,
    }
}

#[test]
fn lone_not_rejected() {
    assert_eq!(
        validate(&SearchAst::Not(Box::new(literal("x")))),
        Err(ValidateError::UnanchoredNot)
    );
}

#[test]
fn not_with_positive_sibling_ok() {
    assert!(
        validate(&SearchAst::And(vec![
            literal("x"),
            SearchAst::Not(Box::new(literal("y")))
        ]))
        .is_ok()
    );
}

#[test]
fn or_cannot_anchor_not() {
    assert_eq!(
        validate(&SearchAst::Or(vec![
            literal("x"),
            SearchAst::Not(Box::new(literal("y")))
        ])),
        Err(ValidateError::UnanchoredNot)
    );
}

#[test]
fn all_negative_and_and_double_negation_rejected() {
    assert_eq!(
        validate(&SearchAst::And(vec![SearchAst::Not(Box::new(literal(
            "y"
        )))])),
        Err(ValidateError::UnanchoredNot)
    );
    assert_eq!(
        validate(&SearchAst::And(vec![
            literal("x"),
            SearchAst::Not(Box::new(SearchAst::Not(Box::new(literal("y")))))
        ])),
        Err(ValidateError::UnanchoredNot)
    );
}

#[test]
fn empty_groups_and_leaves_rejected() {
    assert_eq!(
        validate(&SearchAst::And(vec![])),
        Err(ValidateError::EmptyGroup)
    );
    assert_eq!(
        validate(&SearchAst::Or(vec![])),
        Err(ValidateError::EmptyGroup)
    );
    assert_eq!(validate(&literal("")), Err(ValidateError::EmptyLeaf));
}

#[test]
fn length_enforced_in_bytes() {
    assert!(validate(&literal(&"x".repeat(MAX_TEXT_BYTES))).is_ok());
    assert_eq!(
        validate(&literal(&"é".repeat(MAX_TEXT_BYTES))),
        Err(ValidateError::TooLong)
    );
}

#[test]
fn depth_enforced_at_exact_boundary() {
    let mut ast = literal("x");
    for _ in 1..MAX_AST_DEPTH {
        ast = SearchAst::And(vec![ast]);
    }
    assert!(validate(&ast).is_ok());
    assert_eq!(
        validate(&SearchAst::And(vec![ast])),
        Err(ValidateError::TooDeep)
    );
}

#[test]
fn not_counts_towards_depth() {
    let mut ast = SearchAst::And(vec![
        literal("positive"),
        SearchAst::Not(Box::new(literal("negative"))),
    ]);
    for _ in 3..MAX_AST_DEPTH {
        ast = SearchAst::And(vec![ast]);
    }
    assert!(validate(&ast).is_ok());
    assert_eq!(
        validate(&SearchAst::And(vec![ast])),
        Err(ValidateError::TooDeep)
    );
}

#[test]
fn breadth_is_bounded_before_semantic_work() {
    assert!(validate(&SearchAst::And(vec![literal("x"); MAX_AST_NODES - 1])).is_ok());
    assert_eq!(
        validate(&SearchAst::And(vec![literal("x"); MAX_AST_NODES])),
        Err(ValidateError::TooManyNodes)
    );
}

#[test]
fn invalid_regex_rejected_in_every_shape() {
    for ast in [
        SearchAst::Regex {
            pattern: "(".into(),
            field: None,
            case_mode: corfedo_query::CaseMode::No,
        },
        SearchAst::Filter(FilterAst::PathRegex("(".into())),
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Regex {
            pattern: "(".into(),
            case_mode: corfedo_query::CaseMode::No,
        })),
    ] {
        assert_eq!(validate(&ast), Err(ValidateError::InvalidRegex));
    }
}

#[test]
fn regex_program_and_pattern_bounds_apply() {
    assert_eq!(
        validate(&SearchAst::Regex {
            pattern: "[a-z]{1000000}".into(),
            field: None,
            case_mode: corfedo_query::CaseMode::No
        }),
        Err(ValidateError::InvalidRegex)
    );
    assert_eq!(
        validate(&SearchAst::Filter(FilterAst::PathRegex(
            "x".repeat(MAX_PATTERN_BYTES + 1)
        ))),
        Err(ValidateError::TooLong)
    );
}

#[test]
fn auto_case_checks_pattern_bytes_before_parsing_syntax() {
    for pattern in [
        "x".repeat(MAX_PATTERN_BYTES + 1),
        "(".repeat(MAX_PATTERN_BYTES + 1),
    ] {
        for ast in [
            SearchAst::Regex {
                pattern: pattern.clone(),
                field: None,
                case_mode: CaseMode::Auto,
            },
            SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Regex {
                pattern: pattern.clone(),
                case_mode: CaseMode::Auto,
            })),
        ] {
            assert_eq!(validate(&ast), Err(ValidateError::TooLong));
        }
    }
}

#[test]
fn glob_syntax_is_validated() {
    assert!(
        validate(&SearchAst::Filter(FilterAst::PathGlob(
            "src/**/*.rs".into()
        )))
        .is_ok()
    );
    assert_eq!(
        validate(&SearchAst::Filter(FilterAst::PathGlob("[".into()))),
        Err(ValidateError::InvalidGlob)
    );
}

#[test]
fn literal_punctuation_ok() {
    assert!(
        validate(&SearchAst::Literal {
            text: "HttpClient::new()".into(),
            field: None,
            case_mode: CaseMode::Yes
        })
        .is_ok()
    );
}

#[test]
fn unsupported_operations_are_rejected() {
    for field in [Field::Language, Field::Extension] {
        assert_eq!(
            validate(&SearchAst::Regex {
                pattern: ".*".into(),
                field: Some(field),
                case_mode: CaseMode::No
            }),
            Err(ValidateError::UnsupportedField)
        );
    }
}

#[test]
fn symbol_kind_tokens_are_total_and_canonical() {
    for k in SymbolKind::ALL {
        assert_eq!(SymbolKind::from_token(k.as_token()), Some(k));
    }
    assert_eq!(SymbolKind::from_token("Function"), None);
}

#[test]
fn aggregate_text_budget_applies_before_pattern_compilation() {
    // Not identifiers, so the phrases give no terms.
    let ast = SearchAst::And(vec![
        literal(&"-".repeat(MAX_TEXT_BYTES));
        MAX_QUERY_TEXT_BYTES / MAX_TEXT_BYTES
    ]);
    assert!(validate(&ast).is_ok());
    let ast = SearchAst::And(vec![
        literal(&"-".repeat(MAX_TEXT_BYTES));
        MAX_QUERY_TEXT_BYTES / MAX_TEXT_BYTES + 1
    ]);
    assert_eq!(validate(&ast), Err(ValidateError::TooMuchText));
}

#[test]
fn distinct_compiled_programs_are_bounded_and_reused() {
    let regex = |i| SearchAst::Regex {
        pattern: format!("a{i}"),
        field: None,
        case_mode: corfedo_query::CaseMode::Yes,
    };
    let query =
        corfedo_query::PreparedQuery::new(SearchAst::Or((0..64).map(regex).collect())).unwrap();
    assert_eq!(query.patterns().regexes.len(), 64);
    assert!(matches!(
        corfedo_query::PreparedQuery::new(SearchAst::Or((0..65).map(regex).collect())),
        Err(corfedo_query::ValidateError::TooManyPatterns)
    ));
    let query = corfedo_query::PreparedQuery::new(SearchAst::Or(vec![regex(1), regex(1)])).unwrap();
    assert_eq!(query.patterns().regexes.len(), 1);
}

#[test]
fn byte_regex_cache_keeps_utf8_pattern_admission() {
    for pattern in [r"(?-u:\xFF)", r"(?-u:.)"] {
        assert!(regex::Regex::new(pattern).is_err());
        assert!(
            PreparedQuery::new(SearchAst::Regex {
                pattern: pattern.into(),
                field: None,
                case_mode: CaseMode::Yes
            })
            .is_err()
        );
    }
    assert!(
        PreparedQuery::new(SearchAst::Regex {
            pattern: r"(?-u:abc)".into(),
            field: None,
            case_mode: CaseMode::Yes
        })
        .is_ok()
    );
}
