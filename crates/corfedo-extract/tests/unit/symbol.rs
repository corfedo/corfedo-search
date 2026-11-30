use super::*;

#[test]
fn camel_case_splits_pascal() {
    assert_eq!(
        camel_case_tokenize("HttpClientFactory"),
        "http client factory"
    );
}

#[test]
fn camel_case_splits_snake() {
    assert_eq!(camel_case_tokenize("get_user_name"), "get user name");
}

#[test]
fn camel_case_keeps_acronym_runs() {
    assert_eq!(camel_case_tokenize("HTTPSConnection"), "https connection");
    assert_eq!(camel_case_tokenize("XMLParser"), "xml parser");
}
