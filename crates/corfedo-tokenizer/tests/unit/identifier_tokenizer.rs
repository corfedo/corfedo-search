use super::*;

fn tokens(input: &str) -> Vec<String> {
    let mut tok = IdentifierTokenizer::default();
    let mut stream = tok.token_stream(input);
    let mut out = Vec::new();
    while stream.advance() {
        out.push(stream.token().text.clone());
    }
    out
}

#[test]
fn pascal_case_is_one_token() {
    assert_eq!(tokens("HttpClientFactory"), vec!["HttpClientFactory"]);
}

#[test]
fn snake_case_is_one_token() {
    assert_eq!(tokens("aws_ami_generator"), vec!["aws_ami_generator"]);
}

#[test]
fn punctuated_text_splits() {
    assert_eq!(tokens("foo.bar()"), vec!["foo", "bar"]);
}

#[test]
fn whitespace_splits() {
    assert_eq!(tokens("client factory"), vec!["client", "factory"]);
}

#[test]
fn digits_stay_in_identifier() {
    assert_eq!(tokens("foo_bar_42"), vec!["foo_bar_42"]);
    assert_eq!(tokens("HttpClient2"), vec!["HttpClient2"]);
}

#[test]
fn unicode_letters_count_as_identifier() {
    assert_eq!(tokens("PigCaféFactory"), vec!["PigCaféFactory"]);
}

#[test]
fn empty_input() {
    assert!(tokens("").is_empty());
}

#[test]
fn leading_trailing_separators() {
    assert_eq!(tokens("  foo  "), vec!["foo"]);
}

#[test]
fn offsets_preserved() {
    let mut tok = IdentifierTokenizer::default();
    let mut stream = tok.token_stream("foo bar");
    stream.advance();
    assert_eq!(stream.token().offset_from, 0);
    assert_eq!(stream.token().offset_to, 3);
    stream.advance();
    assert_eq!(stream.token().offset_from, 4);
    assert_eq!(stream.token().offset_to, 7);
}
