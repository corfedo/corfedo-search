use super::*;

#[test]
fn test_pubspec_yaml_basic() {
    let content = r#"name: my_app
version: 1.0.0

dependencies:
  http: ^1.1.0
  path: ^1.8.0
  provider: "^6.0.0"

dev_dependencies:
  test: ^1.24.0
  mockito: ^5.4.0
"#;
    let parser = DartParser;
    let edges = parser.parse_manifest("pubspec.yaml", content).unwrap();
    assert_eq!(edges.len(), 5);

    let http = edges.iter().find(|e| e.to.name == "http").unwrap();
    assert_eq!(http.to.version, "^1.1.0");
    assert_eq!(http.dep_kind, DepKind::Runtime);
    assert_eq!(http.from.name, "my_app");
    assert_eq!(http.to.ecosystem, Ecosystem::Pub);
    assert_eq!(http.resolution_kind, ResolutionKind::Declared);

    let test = edges.iter().find(|e| e.to.name == "test").unwrap();
    assert_eq!(test.dep_kind, DepKind::Dev);
    assert_eq!(test.to.version, "^1.24.0");
}

#[test]
fn test_pubspec_yaml_map_version() {
    let content = r#"name: my_app

dependencies:
  some_pkg:
    version: ^2.0.0
    hosted: https://custom.pub.dev
  path_dep:
    path: ../local_pkg
"#;
    let parser = DartParser;
    let edges = parser.parse_manifest("pubspec.yaml", content).unwrap();
    assert_eq!(edges.len(), 2);

    let some_pkg = edges.iter().find(|e| e.to.name == "some_pkg").unwrap();
    assert_eq!(some_pkg.to.version, "^2.0.0");

    let path_dep = edges.iter().find(|e| e.to.name == "path_dep").unwrap();
    assert_eq!(path_dep.to.version, ""); // path deps have no version
}

#[test]
fn test_pubspec_yaml_skips_flutter_sdk() {
    let content = r#"name: my_app

dependencies:
  flutter:
    sdk: flutter
  cupertino_icons: ^1.0.0
"#;
    let parser = DartParser;
    let edges = parser.parse_manifest("pubspec.yaml", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "cupertino_icons");
}

#[test]
fn test_pubspec_lock_basic() {
    let content = r#"packages:
  http:
    dependency: "direct main"
    description:
      name: http
      sha256: abc123
      url: "https://pub.dev"
    source: hosted
    version: "1.1.2"
  test:
    dependency: "direct dev"
    description:
      name: test
      sha256: def456
      url: "https://pub.dev"
    source: hosted
    version: "1.24.9"
  collection:
    dependency: transitive
    description:
      name: collection
      sha256: ghi789
      url: "https://pub.dev"
    source: hosted
    version: "1.18.0"
sdks:
  dart: ">=3.2.0 <4.0.0"
"#;
    let parser = DartParser;
    let edges = parser.parse_lock("pubspec.lock", content).unwrap().unwrap();
    assert_eq!(edges.len(), 3);

    let http = edges.iter().find(|e| e.to.name == "http").unwrap();
    assert_eq!(http.to.version, "1.1.2");
    assert_eq!(http.dep_kind, DepKind::Runtime);
    assert_eq!(http.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(http.to.ecosystem, Ecosystem::Pub);

    let test = edges.iter().find(|e| e.to.name == "test").unwrap();
    assert_eq!(test.dep_kind, DepKind::Dev);

    let collection = edges.iter().find(|e| e.to.name == "collection").unwrap();
    assert_eq!(collection.dep_kind, DepKind::Runtime); // transitive -> Runtime
    assert_eq!(collection.to.version, "1.18.0");
}

#[test]
fn test_published_packages() {
    let content = "name: my_package\nversion: 1.0.0\n";
    let parser = DartParser;
    let pkgs = parser.published_packages("pubspec.yaml", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my_package");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Pub);
}

#[test]
fn test_published_packages_no_name() {
    let content = "version: 1.0.0\n";
    let parser = DartParser;
    let pkgs = parser.published_packages("pubspec.yaml", content);
    assert!(pkgs.is_empty());
}

#[test]
fn test_invalid_yaml() {
    let parser = DartParser;
    let result = parser.parse_manifest("pubspec.yaml", "{{{{invalid");
    assert!(matches!(result, Err(DepParseError::ParseFailure { .. })));
}

#[test]
fn test_all_edges_tagged_pub() {
    let content = "name: app\ndependencies:\n  http: ^1.0.0\n";
    let parser = DartParser;
    let edges = parser.parse_manifest("pubspec.yaml", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Pub));
    assert!(edges.iter().all(|e| e.from.ecosystem == Ecosystem::Pub));
}

#[test]
fn pubspec_lock_states_directness() {
    let content = r#"packages:
  http:
    dependency: "direct main"
    description: {name: http, sha256: "aa", url: "https://pub.dev"}
    source: hosted
    version: "1.1.0"
  mockito:
    dependency: "direct dev"
    description: {name: mockito, sha256: "bb", url: "https://pub.dev"}
    source: hosted
    version: "5.4.0"
  meta:
    dependency: "direct overridden"
    description: {name: meta, sha256: "cc", url: "https://pub.dev"}
    source: hosted
    version: "1.9.1"
  async:
    dependency: transitive
    description: {name: async, sha256: "dd", url: "https://pub.dev"}
    source: hosted
    version: "2.11.0"
  flutter:
    dependency: "direct main"
    description: flutter
    source: sdk
    version: "0.0.0"
  odd:
    source: sdk
    description: odd
    version: "0.0.0"
"#;
    let edges = DartParser
        .parse_lock("pubspec.lock", content)
        .unwrap()
        .unwrap();
    let direct: Vec<_> = edges
        .iter()
        .map(|e| (e.to.name.as_str(), e.is_direct))
        .collect();
    assert_eq!(
        direct,
        [
            ("http", Some(true)),
            ("mockito", Some(true)),
            ("meta", Some(false)),
            ("async", Some(false)),
            ("flutter", Some(true)),
            ("odd", None),
        ]
    );
}
