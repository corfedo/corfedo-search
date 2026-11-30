use super::*;

fn tokenize(input: &str) -> Vec<String> {
    let mut tok = CodeTokenizer::default();
    let mut stream = tok.token_stream(input);
    let mut out = Vec::new();
    while stream.advance() {
        out.push(stream.token().text.clone());
    }
    out
}

#[test]
fn camel_case_basic() {
    assert_eq!(
        tokenize("HttpClientFactory"),
        vec!["Http", "Client", "Factory"]
    );
}

#[test]
fn acronym_followed_by_word() {
    assert_eq!(tokenize("RPCResult"), vec!["RPC", "Result"]);
}

#[test]
fn snake_case() {
    assert_eq!(tokenize("my_ami_generator"), vec!["my", "ami", "generator"]);
}

#[test]
fn mixed_unicode_case() {
    // PigCaféFactory2 → Pig, Café, Factory, 2
    assert_eq!(
        tokenize("PigCaféFactory2"),
        vec!["Pig", "Café", "Factory", "2"]
    );
}

#[test]
fn digits_split_from_letters() {
    assert_eq!(tokenize("Factory2"), vec!["Factory", "2"]);
    assert_eq!(tokenize("2Factory"), vec!["2", "Factory"]);
}

#[test]
fn leading_trailing_separators_ignored() {
    assert_eq!(tokenize("  foo.bar  "), vec!["foo", "bar"]);
}

#[test]
fn mixed_separators() {
    assert_eq!(
        tokenize("foo-bar_baz.qux"),
        vec!["foo", "bar", "baz", "qux"]
    );
}

#[test]
fn empty_input() {
    assert!(tokenize("").is_empty());
}

#[test]
fn all_separators() {
    assert!(tokenize("---___...   ").is_empty());
}

#[test]
fn lone_acronym() {
    assert_eq!(tokenize("HTTP"), vec!["HTTP"]);
}

#[test]
fn single_word_lowercase() {
    assert_eq!(tokenize("client"), vec!["client"]);
}

#[test]
fn single_word_uppercase() {
    assert_eq!(tokenize("CLIENT"), vec!["CLIENT"]);
}

#[test]
fn kebab_case_with_numbers() {
    assert_eq!(tokenize("aws-ami-v2"), vec!["aws", "ami", "v", "2"]);
}

#[test]
fn multiple_acronyms() {
    assert_eq!(tokenize("XMLHTTPRequest"), vec!["XMLHTTP", "Request"]);
}

#[test]
fn numeric_only() {
    assert_eq!(tokenize("12345"), vec!["12345"]);
}

/// A single-letter acronym remains separate from the following PascalCase word.
#[test]
fn single_leading_upper_followed_by_upper_then_lower() {
    assert_eq!(
        tokenize("TPigCafeFactory"),
        vec!["T", "Pig", "Cafe", "Factory"]
    );
}

/// underscore-delimited run of uppercase letters.
#[test]
fn screaming_snake() {
    assert_eq!(tokenize("PIG_CAFE_FACTORY"), vec!["PIG", "CAFE", "FACTORY"]);
}

/// identifiers is treated as separators.
#[test]
fn punctuated_between_words() {
    assert_eq!(
        tokenize("PIG# Cafe@FACTORY"),
        vec!["PIG", "Cafe", "FACTORY"]
    );
}

#[test]
fn offsets_are_byte_accurate() {
    let mut tok = CodeTokenizer::default();
    let input = "HttpClient";
    let mut stream = tok.token_stream(input);
    stream.advance();
    let t = stream.token();
    assert_eq!(t.text, "Http");
    assert_eq!(t.offset_from, 0);
    assert_eq!(t.offset_to, 4);
    stream.advance();
    let t = stream.token();
    assert_eq!(t.text, "Client");
    assert_eq!(t.offset_from, 4);
    assert_eq!(t.offset_to, 10);
}

#[test]
fn unicode_offsets() {
    // Café takes 5 bytes (C + a + é=2 + é=... wait, é is 2 bytes).
    // PigCafé → Pig (0..3), Café (3..8)
    let mut tok = CodeTokenizer::default();
    let mut stream = tok.token_stream("PigCafé");
    stream.advance();
    let t = stream.token().clone();
    assert_eq!(t.text, "Pig");
    assert_eq!(t.offset_from, 0);
    assert_eq!(t.offset_to, 3);
    stream.advance();
    let t = stream.token().clone();
    assert_eq!(t.text, "Café");
    assert_eq!(t.offset_from, 3);
    // Café: C(1) + a(1) + f(1) + é(2) = 5
    assert_eq!(t.offset_to, 8);
}
