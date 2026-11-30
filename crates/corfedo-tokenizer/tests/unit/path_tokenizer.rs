use super::*;

fn tokens(input: &str) -> Vec<String> {
    let mut tok = PathTokenizer::default();
    let mut stream = tok.token_stream(input);
    let mut out = Vec::new();
    while stream.advance() {
        out.push(stream.token().text.clone());
    }
    out
}

#[test]
fn path_segments() {
    assert_eq!(
        tokens("src/auth/HttpClient.cs"),
        vec!["src", "auth", "HttpClient", "cs"]
    );
}

#[test]
fn windows_backslash() {
    assert_eq!(
        tokens("src\\auth\\main.py"),
        vec!["src", "auth", "main", "py"]
    );
}

#[test]
fn hyphen_underscore() {
    assert_eq!(tokens("my-file_name.ts"), vec!["my", "file", "name", "ts"]);
}

#[test]
fn no_camelcase_split() {
    assert_eq!(tokens("HttpClient"), vec!["HttpClient"]);
}

#[test]
fn leading_slash() {
    assert_eq!(tokens("/a/b/c"), vec!["a", "b", "c"]);
}

#[test]
fn empty_input() {
    assert!(tokens("").is_empty());
}
