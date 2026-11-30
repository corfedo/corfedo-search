use super::*;

#[test]
fn code_analyzer_splits_and_folds() {
    let mut a = build_code_analyzer();
    assert_eq!(
        analyze(&mut a, "HttpClientFactory"),
        vec!["http", "client", "factory"]
    );
}

#[test]
fn code_analyzer_folds_unicode_diacritics() {
    let mut a = build_code_analyzer();
    assert_eq!(
        analyze(&mut a, "PigCaféFactory2"),
        vec!["pig", "cafe", "factory", "2"]
    );
}

#[test]
fn stemmed_spans_cover_the_written_words() {
    let mut a = build_stemmed_code_analyzer();
    assert_eq!(
        analyze_spans(&mut a, "Advisories, CaféDocumentation"),
        vec![
            ("advisori".to_owned(), 0..10),
            ("cafe".to_owned(), 12..17),
            ("document".to_owned(), 17..30),
        ]
    );
}

#[test]
fn code_analyzer_handles_snake_and_digits() {
    let mut a = build_code_analyzer();
    assert_eq!(
        analyze(&mut a, "aws_ami_generator"),
        vec!["aws", "ami", "generator"]
    );
}

#[test]
fn code_ident_analyzer_keeps_joined_identifiers() {
    let mut a = build_code_ident_analyzer();
    assert_eq!(
        analyze(&mut a, "HttpClientFactory"),
        vec!["httpclientfactory"]
    );
    assert_eq!(
        analyze(&mut a, "aws_ami_generator"),
        vec!["aws_ami_generator"]
    );
    assert_eq!(analyze(&mut a, "foo.bar()"), vec!["foo", "bar"]);
}

#[test]
fn code_ident_analyzer_folds_unicode() {
    let mut a = build_code_ident_analyzer();
    assert_eq!(analyze(&mut a, "PigCafé"), vec!["pigcafe"]);
}

#[test]
fn path_analyzer_emits_segments() {
    let mut a = build_path_analyzer();
    assert_eq!(
        analyze(&mut a, "src/Auth/HttpClient.cs"),
        vec!["src", "auth", "httpclient", "cs"]
    );
}

#[test]
fn path_analyzer_does_not_split_camel() {
    let mut a = build_path_analyzer();
    // path_parts keeps identifier tokens intact — CamelCase is NOT split.
    // The "httpclient" token covers the segment; the `code` analyzer
    // handles within-identifier splits separately.
    assert_eq!(analyze(&mut a, "HttpClient"), vec!["httpclient"]);
}

#[test]
fn code_analyzer_discards_ultra_long_tokens() {
    let mut a = build_code_analyzer();
    let long = "a".repeat(CODE_MAX_TOKEN_LEN + 1);
    assert!(analyze(&mut a, &long).is_empty());
}

#[test]
fn code_ident_analyzer_discards_ultra_long_tokens() {
    let mut a = build_code_ident_analyzer();
    let long = "a".repeat(CODE_IDENT_MAX_TOKEN_LEN + 1);
    assert!(analyze(&mut a, &long).is_empty());
}

#[test]
fn code_analyzer_never_emits_joined_token() {
    let mut a = build_code_analyzer();
    let tokens = analyze(&mut a, "HttpClient");
    assert!(!tokens.contains(&"httpclient".to_string()));
}

/// Invariant: `code_ident` NEVER splits CamelCase.
#[test]
fn code_ident_analyzer_never_splits_camel() {
    let mut a = build_code_ident_analyzer();
    let tokens = analyze(&mut a, "HttpClient");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0], "httpclient");
}

#[test]
fn register_all_installs_three_analyzers() {
    let mgr = TokenizerManager::new();
    register_all(&mgr);
    assert!(mgr.get(CODE_ANALYZER).is_some());
    assert!(mgr.get(CODE_IDENT_ANALYZER).is_some());
    assert!(mgr.get(PATH_ANALYZER).is_some());
}

#[test]
fn registered_analyzers_are_useable() {
    let mgr = TokenizerManager::new();
    register_all(&mgr);
    let mut a = mgr.get(CODE_ANALYZER).unwrap();
    assert_eq!(analyze(&mut a, "ClientFactory"), vec!["client", "factory"]);
}
