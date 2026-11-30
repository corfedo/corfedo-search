use super::*;

#[test]
fn placeholders_are_template_tokens() {
    for (version, token) in [
        ("@project.version@", Some("@project.version@")),
        ("$version$", Some("$version$")),
        ("[$version$]", Some("$version$")),
        ("{VERSION}", Some("{VERSION}")),
        ("1.0-@suffix@", Some("@suffix@")),
        ("${jackson.version}", None),
        ("$(SerilogVersion)", None),
        ("$major$minor", None),
        ("1.2.3", None),
        ("[1.0,2.0)", None),
        ("@", None),
    ] {
        assert_eq!(placeholder(version), token, "{version}");
    }
}
