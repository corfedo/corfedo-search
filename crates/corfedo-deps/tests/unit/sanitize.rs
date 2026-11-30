use super::*;

#[test]
fn urls_lose_userinfo_and_query_in_any_string() {
    assert_eq!(
        text("git+https://user:token@github.com/x/y.git?auth=secret#abc").unwrap(),
        "git+https://github.com/x/y.git#abc"
    );
    assert_eq!(
        text("foo@https://u:p@host.example/a.tgz?t=1 || 1.0").unwrap(),
        "foo@https://host.example/a.tgz || 1.0"
    );
    assert_eq!(text("^1.2.3").unwrap(), "^1.2.3");
    assert_eq!(text("lodash@npm:4.17.21").unwrap(), "lodash@npm:4.17.21");
    assert!(text("https://[bad").is_none());
    assert!(text("x ://y").is_none());
}

#[test]
fn locators_also_lose_fragments_and_scp_users() {
    assert_eq!(
        locator("git+ssh://git@github.com/x/y.git#v1").unwrap(),
        "git+ssh://github.com/x/y.git"
    );
    assert_eq!(
        locator("git@github.com:x/y.git#main").unwrap(),
        "github.com:x/y.git"
    );
    assert_eq!(locator("../local/path").unwrap(), "../local/path");
    assert_eq!(locator("github:x/y").unwrap(), "github:x/y");
    assert_eq!(
        query("git+https://github.com/x/y?rev=abc#def", "rev").as_deref(),
        Some("abc")
    );
}
