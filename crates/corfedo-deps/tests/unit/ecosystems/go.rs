use super::*;

#[test]
fn test_basic_go_mod() {
    let content = r#"module github.com/example/myapp

go 1.22

require (
	golang.org/x/text v0.14.0
	github.com/gin-gonic/gin v1.9.1
	github.com/stretchr/testify v1.8.4 // indirect
)

require github.com/single/dep v1.0.0
"#;
    let parser = GoParser;
    let edges = parser.parse_manifest("go.mod", content).unwrap();
    assert_eq!(edges.len(), 4);

    let text = edges
        .iter()
        .find(|e| e.to.name == "golang.org/x/text")
        .unwrap();
    assert_eq!(text.to.version, "v0.14.0");
    assert_eq!(text.from.name, "github.com/example/myapp");
    assert_eq!(text.dep_kind, DepKind::Runtime);
    assert_eq!(text.resolution_kind, ResolutionKind::Pinned);

    let single = edges
        .iter()
        .find(|e| e.to.name == "github.com/single/dep")
        .unwrap();
    assert_eq!(single.to.version, "v1.0.0");
}

#[test]
fn test_replace_directive() {
    let content = r#"module github.com/example/app

go 1.22

require (
	github.com/original/pkg v1.0.0
	github.com/other/pkg v2.0.0
)

replace github.com/original/pkg v1.0.0 => github.com/fork/pkg v1.1.0
"#;
    let parser = GoParser;
    let edges = parser.parse_manifest("go.mod", content).unwrap();
    assert_eq!(edges.len(), 2);

    // The replaced package should use the fork's path/version
    let replaced = edges
        .iter()
        .find(|e| e.to.name == "github.com/fork/pkg")
        .unwrap();
    assert_eq!(replaced.to.version, "v1.1.0");

    // The non-replaced one stays the same
    let other = edges
        .iter()
        .find(|e| e.to.name == "github.com/other/pkg")
        .unwrap();
    assert_eq!(other.to.version, "v2.0.0");
}

#[test]
fn test_replace_block() {
    let content = r#"module github.com/example/app

go 1.22

require github.com/old/lib v1.0.0

replace (
	github.com/old/lib => github.com/new/lib v2.0.0
)
"#;
    let parser = GoParser;
    let edges = parser.parse_manifest("go.mod", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "github.com/new/lib");
    assert_eq!(edges[0].to.version, "v2.0.0");
}

#[test]
fn test_exclude_directive() {
    let content = r#"module github.com/example/app

go 1.22

require (
	github.com/pkg/errors v0.9.0
	github.com/bad/pkg v1.0.0
)

exclude github.com/bad/pkg v1.0.0
"#;
    let parser = GoParser;
    let edges = parser.parse_manifest("go.mod", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "github.com/pkg/errors");
}

#[test]
fn test_empty_go_mod() {
    let content = "module github.com/example/app\n\ngo 1.22\n";
    let parser = GoParser;
    let edges = parser.parse_manifest("go.mod", content).unwrap();
    assert!(edges.is_empty());
}

#[test]
fn test_parse_lock_returns_none() {
    let parser = GoParser;
    let result = parser.parse_lock("go.sum", "some content").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages() {
    let content = "module github.com/myorg/mylib\n\ngo 1.22\n";
    let parser = GoParser;
    let pkgs = parser.published_packages("go.mod", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "github.com/myorg/mylib");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Go);
}

#[test]
fn test_all_edges_pinned() {
    let content = r#"module github.com/example/app

go 1.22

require github.com/pkg/errors v0.9.0
"#;
    let parser = GoParser;
    let edges = parser.parse_manifest("go.mod", content).unwrap();
    assert!(
        edges
            .iter()
            .all(|e| e.resolution_kind == ResolutionKind::Pinned)
    );
}
