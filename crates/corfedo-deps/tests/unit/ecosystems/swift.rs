use super::*;

#[test]
fn test_package_swift_basic() {
    let content = r#"// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "MyApp",
    dependencies: [
        .package(url: "https://github.com/apple/swift-argument-parser.git", from: "1.2.0"),
        .package(url: "https://github.com/vapor/vapor.git", exact: "4.89.0"),
    ]
)
"#;
    let parser = SwiftParser;
    let edges = parser.parse_manifest("Package.swift", content).unwrap();
    assert_eq!(edges.len(), 2);

    let arg_parser = edges
        .iter()
        .find(|e| e.to.name == "swift-argument-parser")
        .unwrap();
    assert_eq!(arg_parser.to.version, "1.2.0");
    assert_eq!(arg_parser.dep_kind, DepKind::Runtime);
    assert_eq!(arg_parser.to.ecosystem, Ecosystem::Swift);
    assert_eq!(arg_parser.resolution_kind, ResolutionKind::Declared);

    let vapor = edges.iter().find(|e| e.to.name == "vapor").unwrap();
    assert_eq!(vapor.to.version, "4.89.0");
}

#[test]
fn test_package_swift_up_to_next_major() {
    let content = r#"
let package = Package(
    name: "Foo",
    dependencies: [
        .package(url: "https://github.com/org/lib.git", .upToNextMajor(from: "2.0.0")),
    ]
)
"#;
    let parser = SwiftParser;
    let edges = parser.parse_manifest("Package.swift", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "lib");
    assert_eq!(edges[0].to.version, "2.0.0");
}

#[test]
fn test_package_resolved_v2() {
    let json = r#"{
  "pins": [
    {
      "identity": "swift-argument-parser",
      "kind": "remoteSourceControl",
      "location": "https://github.com/apple/swift-argument-parser.git",
      "state": {
        "revision": "abc123",
        "version": "1.2.3"
      }
    },
    {
      "identity": "vapor",
      "kind": "remoteSourceControl",
      "location": "https://github.com/vapor/vapor.git",
      "state": {
        "revision": "def456",
        "version": "4.89.0"
      }
    }
  ],
  "version": 2
}"#;
    let parser = SwiftParser;
    let edges = parser
        .parse_lock("Package.resolved", json)
        .unwrap()
        .unwrap();
    assert_eq!(edges.len(), 2);

    let arg = edges
        .iter()
        .find(|e| e.to.name == "swift-argument-parser")
        .unwrap();
    assert_eq!(arg.to.version, "1.2.3");
    assert_eq!(arg.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(arg.to.ecosystem, Ecosystem::Swift);

    let vapor = edges.iter().find(|e| e.to.name == "vapor").unwrap();
    assert_eq!(vapor.to.version, "4.89.0");
}

#[test]
fn test_package_resolved_v3() {
    let json = r#"{
  "pins": [
    {
      "identity": "swift-collections",
      "kind": "remoteSourceControl",
      "location": "https://github.com/apple/swift-collections.git",
      "state": {
        "revision": "abc",
        "version": "1.0.5"
      }
    }
  ],
  "version": 3
}"#;
    let parser = SwiftParser;
    let edges = parser
        .parse_lock("Package.resolved", json)
        .unwrap()
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "swift-collections");
    assert_eq!(edges[0].to.version, "1.0.5");
}

#[test]
fn test_package_resolved_v1_unsupported() {
    let json = r#"{"version": 1, "object": {"pins": []}}"#;
    let parser = SwiftParser;
    let result = parser.parse_lock("Package.resolved", json);
    assert!(matches!(
        result,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
}

#[test]
fn test_published_packages() {
    let content = r#"let package = Package(name: "MyLibrary", products: [])"#;
    let parser = SwiftParser;
    let pkgs = parser.published_packages("Package.swift", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "MyLibrary");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Swift);
}

#[test]
fn test_extract_package_name_from_url() {
    assert_eq!(
        extract_package_name_from_url("https://github.com/apple/swift-argument-parser.git"),
        "swift-argument-parser"
    );
    assert_eq!(
        extract_package_name_from_url("https://github.com/vapor/vapor"),
        "vapor"
    );
}

#[test]
fn test_package_resolved_no_version_in_state() {
    let json = r#"{
  "pins": [
    {
      "identity": "branch-dep",
      "kind": "remoteSourceControl",
      "location": "https://github.com/org/branch-dep.git",
      "state": {
        "branch": "main",
        "revision": "abc123"
      }
    }
  ],
  "version": 2
}"#;
    let parser = SwiftParser;
    let edges = parser
        .parse_lock("Package.resolved", json)
        .unwrap()
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "branch-dep");
    assert_eq!(edges[0].to.version, ""); // No version for branch pins
}
