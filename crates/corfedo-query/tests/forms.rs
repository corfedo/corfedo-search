use corfedo_query::analysis::{MAX_FORM_BYTES, Term, TermKind, TermRole};

fn term(kind: TermKind, text: &str, variants: &[&str]) -> Term {
    Term {
        text: text.into(),
        kind,
        role: TermRole::Topic,
        variants: variants.iter().map(|v| v.to_string()).collect(),
    }
}

#[test]
fn a_part_over_the_form_bytes_is_cut() {
    let long = format!("{}_name", "x".repeat(MAX_FORM_BYTES));
    let symbol = term(TermKind::Symbol, &long, &[]);
    assert_eq!(symbol.parts().collect::<Vec<_>>(), [long.as_str()]);
    assert_eq!(symbol.content_forms(), ["x".repeat(MAX_FORM_BYTES)]);
    assert_eq!(symbol.path_forms(), ["x".repeat(MAX_FORM_BYTES)]);
}

#[test]
fn forms_are_the_parts_of_the_text() {
    let word = term(TermKind::Word, "key:value", &[]);
    assert_eq!(word.parts().collect::<Vec<_>>(), ["key", "value"]);
    assert_eq!(word.content_forms(), ["key", "value"]);
    assert_eq!(word.path_forms(), ["key", "value"]);
}

#[test]
fn a_symbol_with_uppercase_keeps_its_case_in_content_only() {
    let symbol = term(TermKind::Symbol, "src/Config.yaml", &[]);
    assert_eq!(symbol.content_forms(), ["src", "Config", "yaml"]);
    assert_eq!(symbol.path_forms(), ["src", "config", "yaml"]);
    let lower = term(TermKind::Symbol, "parse_header", &[]);
    assert_eq!(lower.content_forms(), ["parse_header"]);
}

#[test]
fn a_stem_variant_covers_its_word() {
    let word = term(TermKind::Word, "tokens", &["token"]);
    assert_eq!(word.parts().collect::<Vec<_>>(), ["tokens", "token"]);
    assert_eq!(word.content_forms(), ["token"]);
    assert_eq!(word.path_forms(), ["token"]);
}

#[test]
fn forms_identical_after_lowercasing_are_one() {
    let symbol = term(TermKind::Symbol, "HTTP.http", &[]);
    assert_eq!(symbol.content_forms(), ["HTTP", "http"]);
    assert_eq!(symbol.path_forms(), ["http"]);
}
