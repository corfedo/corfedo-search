use super::*;

#[test]
fn test_vcpkg_json_basic() {
    let content = r#"{
  "name": "my-project",
  "version": "1.0.0",
  "dependencies": [
    "fmt",
    "spdlog",
    {
      "name": "boost-asio",
      "version>=": "1.80.0"
    }
  ]
}"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("vcpkg.json", content).unwrap();
    assert_eq!(edges.len(), 3);

    let fmt = edges.iter().find(|e| e.to.name == "fmt").unwrap();
    assert_eq!(fmt.to.version, "");
    assert_eq!(fmt.dep_kind, DepKind::Runtime);
    assert_eq!(fmt.to.ecosystem, Ecosystem::Vcpkg);
    assert_eq!(fmt.resolution_kind, ResolutionKind::Declared);

    let boost = edges.iter().find(|e| e.to.name == "boost-asio").unwrap();
    assert_eq!(boost.to.version, "1.80.0");
}

#[test]
fn test_vcpkg_json_features_stripped() {
    let content = r#"{
  "name": "app",
  "dependencies": [
    "curl[ssl,http2]",
    {"name": "openssl[tools]", "version>=": "3.0.0"}
  ]
}"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("vcpkg.json", content).unwrap();
    assert_eq!(edges.len(), 2);

    let curl = edges.iter().find(|e| e.to.name == "curl").unwrap();
    assert_eq!(curl.to.version, "");

    let openssl = edges.iter().find(|e| e.to.name == "openssl").unwrap();
    assert_eq!(openssl.to.version, "3.0.0");
}

#[test]
fn test_vcpkg_json_overrides() {
    let content = r#"{
  "name": "my-project",
  "dependencies": ["fmt"],
  "overrides": [
    {"name": "fmt", "version": "10.1.1"},
    {"name": "zlib", "version": "1.3.0"}
  ]
}"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("vcpkg.json", content).unwrap();

    let pinned: Vec<_> = edges
        .iter()
        .filter(|e| e.resolution_kind == ResolutionKind::Pinned)
        .collect();
    assert_eq!(pinned.len(), 2);

    let fmt_pinned = pinned.iter().find(|e| e.to.name == "fmt").unwrap();
    assert_eq!(fmt_pinned.to.version, "10.1.1");
}

#[test]
fn test_conanfile_txt_basic() {
    let content = r#"[requires]
zlib/1.2.13
openssl/3.1.0
boost/1.83.0

[build_requires]
cmake/3.27.0

[tool_requires]
ninja/1.11.1
"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("conanfile.txt", content).unwrap();
    assert_eq!(edges.len(), 5);

    let zlib = edges.iter().find(|e| e.to.name == "zlib").unwrap();
    assert_eq!(zlib.to.version, "1.2.13");
    assert_eq!(zlib.dep_kind, DepKind::Runtime);
    assert_eq!(zlib.to.ecosystem, Ecosystem::Conan);
    assert_eq!(zlib.resolution_kind, ResolutionKind::Declared);

    let cmake = edges.iter().find(|e| e.to.name == "cmake").unwrap();
    assert_eq!(cmake.dep_kind, DepKind::Build);

    let ninja = edges.iter().find(|e| e.to.name == "ninja").unwrap();
    assert_eq!(ninja.dep_kind, DepKind::Build);
}

#[test]
fn test_conanfile_txt_with_channel() {
    let content = r#"[requires]
pkg/1.0@user/stable
"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("conanfile.txt", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "pkg");
    assert_eq!(edges[0].to.version, "1.0");
}

#[test]
fn test_conanfile_py_basic() {
    let content = r#"from conan import ConanFile

class MyPkgConan(ConanFile):
    name = "my-pkg"
    version = "1.0.0"

    def requirements(self):
        self.requires("zlib/1.2.13")
        self.requires("openssl/3.1.0")

    def build_requirements(self):
        self.build_requires("cmake/3.27.0")
        self.tool_requires("ninja/1.11.1")
"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("conanfile.py", content).unwrap();
    assert_eq!(edges.len(), 4);

    let zlib = edges.iter().find(|e| e.to.name == "zlib").unwrap();
    assert_eq!(zlib.to.version, "1.2.13");
    assert_eq!(zlib.dep_kind, DepKind::Runtime);
    assert_eq!(zlib.to.ecosystem, Ecosystem::Conan);

    let cmake = edges.iter().find(|e| e.to.name == "cmake").unwrap();
    assert_eq!(cmake.dep_kind, DepKind::Build);

    let ninja = edges.iter().find(|e| e.to.name == "ninja").unwrap();
    assert_eq!(ninja.dep_kind, DepKind::Build);
}

#[test]
fn test_conan_lock_v05() {
    let content = r#"{
  "version": "0.5",
  "requires": [
    "zlib/1.2.13#abc123",
    "openssl/3.1.0#def456",
    "boost/1.83.0"
  ]
}"#;
    let parser = CppParser;
    let edges = parser.parse_lock("conan.lock", content).unwrap().unwrap();
    assert_eq!(edges.len(), 3);

    let zlib = edges.iter().find(|e| e.to.name == "zlib").unwrap();
    assert_eq!(zlib.to.version, "1.2.13");
    assert_eq!(zlib.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(zlib.to.ecosystem, Ecosystem::Conan);

    let openssl = edges.iter().find(|e| e.to.name == "openssl").unwrap();
    assert_eq!(openssl.to.version, "3.1.0");

    let boost = edges.iter().find(|e| e.to.name == "boost").unwrap();
    assert_eq!(boost.to.version, "1.83.0");
}

#[test]
fn test_conan_lock_v1_graph_lock() {
    let content = r#"{
  "version": "0.5",
  "graph_lock": {
    "nodes": {
      "0": {
        "ref": "my-app/1.0",
        "requires": ["1", "2"]
      },
      "1": {
        "ref": "zlib/1.2.13@_/_"
      },
      "2": {
        "ref": "openssl/3.1.0@user/channel"
      }
    }
  }
}"#;
    let parser = CppParser;
    let edges = parser.parse_lock("conan.lock", content).unwrap().unwrap();
    assert_eq!(edges.len(), 3);

    let zlib = edges.iter().find(|e| e.to.name == "zlib").unwrap();
    assert_eq!(zlib.to.version, "1.2.13");
    assert_eq!(zlib.resolution_kind, ResolutionKind::Pinned);

    let openssl = edges.iter().find(|e| e.to.name == "openssl").unwrap();
    assert_eq!(openssl.to.version, "3.1.0");
}

#[test]
fn test_conan_lock_unsupported_version() {
    let content = r#"{"version": "1.0", "requires": []}"#;
    let parser = CppParser;
    let result = parser.parse_lock("conan.lock", content);
    assert!(matches!(
        result,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
}

#[test]
fn test_vcpkg_configuration_returns_none() {
    let content = r#"{"default-registry": {"kind": "git"}}"#;
    let parser = CppParser;
    let result = parser
        .parse_lock("vcpkg-configuration.json", content)
        .unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages_vcpkg() {
    let content = r#"{"name": "my-vcpkg-port", "version": "1.0.0"}"#;
    let parser = CppParser;
    let pkgs = parser.published_packages("vcpkg.json", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my-vcpkg-port");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Vcpkg);
}

#[test]
fn test_published_packages_conanfile_py() {
    let content = r#"class MyConan(ConanFile):
    name = "my-conan-pkg"
    version = "2.0.0"
"#;
    let parser = CppParser;
    let pkgs = parser.published_packages("conanfile.py", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my-conan-pkg");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Conan);
}

#[test]
fn test_vcpkg_deps_tagged_vcpkg() {
    let content = r#"{"name": "app", "dependencies": ["fmt"]}"#;
    let parser = CppParser;
    let edges = parser.parse_manifest("vcpkg.json", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Vcpkg));
}

#[test]
fn test_conan_deps_tagged_conan() {
    let content = "[requires]\nzlib/1.2.13\n";
    let parser = CppParser;
    let edges = parser.parse_manifest("conanfile.txt", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Conan));
}
