use super::*;

#[test]
fn test_cabal_basic() {
    let content = r#"name:           my-package
version:        0.1.0.0
build-type:     Simple

library
  build-depends:
    aeson >=2.1 && <3,
    text >=1.2,
    bytestring
"#;
    let parser = HaskellParser;
    let edges = parser.parse_manifest("my-package.cabal", content).unwrap();
    assert_eq!(edges.len(), 3);

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.to.version, ">=2.1 && <3");
    assert_eq!(aeson.dep_kind, DepKind::Runtime);
    assert_eq!(aeson.to.ecosystem, Ecosystem::Hackage);
    assert_eq!(aeson.resolution_kind, ResolutionKind::Declared);

    let text = edges.iter().find(|e| e.to.name == "text").unwrap();
    assert_eq!(text.to.version, ">=1.2");

    let bs = edges.iter().find(|e| e.to.name == "bytestring").unwrap();
    assert_eq!(bs.to.version, "");
}

#[test]
fn test_cabal_test_section() {
    let content = r#"name: my-pkg
version: 1.0.0

library
  build-depends: aeson >=2.0

test-suite test
  build-depends:
    hspec >=2.0,
    QuickCheck
"#;
    let parser = HaskellParser;
    let edges = parser.parse_manifest("my-pkg.cabal", content).unwrap();

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.dep_kind, DepKind::Runtime);

    let hspec = edges.iter().find(|e| e.to.name == "hspec").unwrap();
    assert_eq!(hspec.dep_kind, DepKind::Dev);

    let qc = edges.iter().find(|e| e.to.name == "QuickCheck").unwrap();
    assert_eq!(qc.dep_kind, DepKind::Dev);
}

#[test]
fn test_cabal_skips_base() {
    let content = r#"library
  build-depends: base >=4.7 && <5, aeson >=2.0
"#;
    let parser = HaskellParser;
    let edges = parser.parse_manifest("test.cabal", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "aeson");
}

#[test]
fn test_package_yaml_basic() {
    let content = r#"name: my-app
version: 0.1.0

dependencies:
  - aeson >= 2.0
  - text
  - bytestring

tests:
  my-app-test:
    dependencies:
      - hspec
      - my-app
"#;
    let parser = HaskellParser;
    let edges = parser.parse_manifest("package.yaml", content).unwrap();

    let runtime: Vec<_> = edges
        .iter()
        .filter(|e| e.dep_kind == DepKind::Runtime)
        .collect();
    assert_eq!(runtime.len(), 3);

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.to.version, ">= 2.0");
    assert_eq!(aeson.dep_kind, DepKind::Runtime);

    let hspec = edges.iter().find(|e| e.to.name == "hspec").unwrap();
    assert_eq!(hspec.dep_kind, DepKind::Dev);
}

#[test]
fn test_stack_yaml_extra_deps() {
    let content = r#"resolver: lts-21.0

extra-deps:
  - aeson-2.1.2.1
  - servant-0.20.1
  - git: https://github.com/org/custom-lib.git
    commit: abc123
"#;
    let parser = HaskellParser;
    let edges = parser.parse_manifest("stack.yaml", content).unwrap();
    assert_eq!(edges.len(), 3);

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.to.version, "2.1.2.1");
    assert_eq!(aeson.dep_kind, DepKind::Runtime);

    let servant = edges.iter().find(|e| e.to.name == "servant").unwrap();
    assert_eq!(servant.to.version, "0.20.1");

    let custom = edges.iter().find(|e| e.to.name == "custom-lib").unwrap();
    assert_eq!(custom.to.version, "abc123");
}

#[test]
fn test_cabal_freeze() {
    let content = r#"constraints:
  any.aeson ==2.1.2.1,
  any.text ==2.0.2,
  bytestring ==0.11.5.3,
  any.base ==4.18.1.0
"#;
    let parser = HaskellParser;
    let edges = parser
        .parse_lock("cabal.project.freeze", content)
        .unwrap()
        .unwrap();

    // base is skipped
    assert_eq!(edges.len(), 3);

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.to.version, "2.1.2.1");
    assert_eq!(aeson.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(aeson.to.ecosystem, Ecosystem::Hackage);

    let text = edges.iter().find(|e| e.to.name == "text").unwrap();
    assert_eq!(text.to.version, "2.0.2");

    let bs = edges.iter().find(|e| e.to.name == "bytestring").unwrap();
    assert_eq!(bs.to.version, "0.11.5.3");
}

#[test]
fn test_stack_yaml_lock() {
    let content = r#"packages:
  - completed:
      hackage: aeson-2.1.2.1@sha256:abc123,5000
      pantry-tree:
        sha256: def456
        size: 1000
    original:
      hackage: aeson-2.1.2.1
  - completed:
      hackage: text-2.0.2@sha256:ghi789,3000
      pantry-tree:
        sha256: jkl012
        size: 500
    original:
      hackage: text-2.0.2
snapshots:
  - completed:
      sha256: xyz
      size: 100
      url: https://raw.githubusercontent.com/...
    original: lts-21.0
"#;
    let parser = HaskellParser;
    let edges = parser
        .parse_lock("stack.yaml.lock", content)
        .unwrap()
        .unwrap();
    assert_eq!(edges.len(), 2);

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.to.version, "2.1.2.1");
    assert_eq!(aeson.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(aeson.to.ecosystem, Ecosystem::Hackage);

    let text = edges.iter().find(|e| e.to.name == "text").unwrap();
    assert_eq!(text.to.version, "2.0.2");
}

#[test]
fn test_cabal_freeze_empty() {
    let content = "constraints:\n";
    let parser = HaskellParser;
    let result = parser.parse_lock("cabal.project.freeze", content).unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages_cabal() {
    let content = "name: my-library\nversion: 1.0.0\n";
    let parser = HaskellParser;
    let pkgs = parser.published_packages("my-library.cabal", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my-library");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Hackage);
}

#[test]
fn test_published_packages_non_cabal() {
    let content = "name: my-app\n";
    let parser = HaskellParser;
    let pkgs = parser.published_packages("package.yaml", content);
    assert!(pkgs.is_empty());
}

#[test]
fn test_split_stack_dep() {
    assert_eq!(
        split_stack_dep("aeson-2.1.2.1"),
        Some(("aeson".to_string(), "2.1.2.1".to_string()))
    );
    assert_eq!(
        split_stack_dep("servant-server-0.20.1"),
        Some(("servant-server".to_string(), "0.20.1".to_string()))
    );
    assert_eq!(
        split_stack_dep("aeson-2.1.2.1@sha256:abc123,5000"),
        Some(("aeson".to_string(), "2.1.2.1".to_string()))
    );
}

#[test]
fn test_cabal_build_depends_same_line() {
    let content = r#"library
  build-depends: aeson >=2.0, text >=1.2
"#;
    let parser = HaskellParser;
    let edges = parser.parse_manifest("test.cabal", content).unwrap();
    assert_eq!(edges.len(), 2);

    let aeson = edges.iter().find(|e| e.to.name == "aeson").unwrap();
    assert_eq!(aeson.to.version, ">=2.0");

    let text = edges.iter().find(|e| e.to.name == "text").unwrap();
    assert_eq!(text.to.version, ">=1.2");
}

#[test]
fn test_all_edges_tagged_hackage() {
    let content = "library\n  build-depends: aeson >=2.0\n";
    let parser = HaskellParser;
    let edges = parser.parse_manifest("test.cabal", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Hackage));
    assert!(edges.iter().all(|e| e.from.ecosystem == Ecosystem::Hackage));
}
