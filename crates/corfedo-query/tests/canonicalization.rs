use corfedo_query::*;
fn literal(s: &str) -> SearchAst {
    SearchAst::Literal {
        text: s.into(),
        field: None,
        case_mode: corfedo_query::CaseMode::No,
    }
}

fn normalised(ast: SearchAst) -> SearchAst {
    PreparedQuery::new(ast).unwrap().ast().clone()
}

#[test]
fn identity_preserves_match_all() {
    assert_eq!(normalised(SearchAst::MatchAll), SearchAst::MatchAll);
}

#[test]
fn identity_preserves_kind_and_name_compose_under_and() {
    let ast = SearchAst::And(vec![
        SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Class)),
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Contains {
            text: "Login".into(),
            case_mode: corfedo_query::CaseMode::No,
        })),
    ]);
    assert_eq!(normalised(ast.clone()), ast);
}

#[test]
fn boolean_order_flattening_and_duplicates_have_one_tree() {
    let a = PreparedQuery::new(SearchAst::And(vec![
        literal("b"),
        literal("a"),
        literal("a"),
    ]))
    .unwrap();
    let b = PreparedQuery::new(SearchAst::And(vec![
        SearchAst::And(vec![literal("a")]),
        literal("b"),
    ]))
    .unwrap();
    assert_eq!(a, b);
    assert_eq!(normalised(a.ast().clone()), *a.ast());
}

#[test]
fn absent_content_field_has_canonical_identity() {
    let a = PreparedQuery::new(literal("x")).unwrap();
    let b = PreparedQuery::new(SearchAst::Literal {
        text: "x".into(),
        field: Some(Field::Content),
        case_mode: corfedo_query::CaseMode::No,
    })
    .unwrap();
    assert_eq!(a.ast(), b.ast());
}

#[test]
fn operation_and_case_affect_identity() {
    let a = PreparedQuery::new(literal("a")).unwrap();
    let b = PreparedQuery::new(SearchAst::Literal {
        text: "a".into(),
        field: None,
        case_mode: corfedo_query::CaseMode::Yes,
    })
    .unwrap();
    assert_ne!(a.ast(), b.ast());
    assert_ne!(
        normalised(SearchAst::And(vec![literal("a"), literal("b")])),
        normalised(SearchAst::Or(vec![literal("a"), literal("b")]))
    );
}

#[test]
fn symbol_filter_kinds_affect_identity() {
    let symbol = |kinds| {
        normalised(SearchAst::Filter(FilterAst::Symbol {
            name: SymbolNameMatcher::Contains {
                text: "route".into(),
                case_mode: corfedo_query::CaseMode::No,
            },
            kinds,
        }))
    };
    let enums = SymbolKinds::NONE.with(SymbolKind::Enum);
    assert_eq!(symbol(enums), symbol(enums));
    assert_ne!(symbol(enums), symbol(enums.with(SymbolKind::Class)));
}
