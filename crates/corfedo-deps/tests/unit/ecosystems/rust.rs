use super::*;

#[test]
fn test_manifest_basic() {
    let content = r#"
[package]
name = "my-app"
version = "0.1.0"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
tokio = "1"

[dev-dependencies]
pretty_assertions = "1"

[build-dependencies]
cc = "1.0"
"#;
    let parser = RustParser;
    let edges = parser.parse_manifest("Cargo.toml", content).unwrap();
    assert_eq!(edges.len(), 4);

    let serde = edges.iter().find(|e| e.to.name == "serde").unwrap();
    assert_eq!(serde.from.name, "my-app");
    assert_eq!(serde.to.version, "1.0");
    assert_eq!(serde.dep_kind, DepKind::Runtime);
    assert_eq!(serde.resolution_kind, ResolutionKind::Declared);

    let tokio = edges.iter().find(|e| e.to.name == "tokio").unwrap();
    assert_eq!(tokio.to.version, "1");

    let pa = edges
        .iter()
        .find(|e| e.to.name == "pretty_assertions")
        .unwrap();
    assert_eq!(pa.dep_kind, DepKind::Dev);

    let cc = edges.iter().find(|e| e.to.name == "cc").unwrap();
    assert_eq!(cc.dep_kind, DepKind::Build);
}

#[test]
fn test_manifest_workspace_deps() {
    let content = r#"
[package]
name = "my-lib"
version = "0.2.0"

[dependencies]
tracing.workspace = true
serde = { workspace = true }
tokio = { version = "1.0", features = ["full"] }
"#;
    let parser = RustParser;
    let edges = parser.parse_manifest("Cargo.toml", content).unwrap();
    assert_eq!(edges.len(), 3);

    let tracing = edges.iter().find(|e| e.to.name == "tracing").unwrap();
    assert_eq!(tracing.to.version, "");

    let serde = edges.iter().find(|e| e.to.name == "serde").unwrap();
    assert_eq!(serde.to.version, "");

    let tokio = edges.iter().find(|e| e.to.name == "tokio").unwrap();
    assert_eq!(tokio.to.version, "1.0");
}

#[test]
fn test_manifest_invalid_toml() {
    let parser = RustParser;
    let result = parser.parse_manifest("Cargo.toml", "not valid {{{{");
    assert!(result.is_err());
}

#[test]
fn lock_entries_name_their_package_and_two_versions_stay_distinct() {
    let content = r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "dup 1.0.0 (git+https://example.org/dup#abc)",
 "rand 0.7.3",
 "rand 0.8.5",
 "serde",
 "unknown",
]

[[package]]
name = "dup"
version = "1.0.0"
source = "git+https://example.org/dup#abc"

[[package]]
name = "dup"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "rand"
version = "0.7.3"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "rand"
version = "0.8.5"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "serde"
version = "1.0.193"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    let lock = RustParser
        .parse_lockfile("Cargo.lock", content, &crate::Isolated)
        .unwrap();
    assert_eq!(lock.version.as_deref(), Some("v4"));
    let e = lock.evidence;
    assert_eq!(e.packages.len(), 6);
    assert!(
        e.packages
            .iter()
            .all(|p| p.location.is_none() && p.dep_kind.is_none() && p.is_direct.is_none())
    );
    let target = |name: &str| {
        let r = e
            .requirements
            .iter()
            .find(|r| format!("{} {}", r.name, r.constraint).trim() == name)
            .unwrap();
        assert_eq!(r.from, Some(0));
        r.resolved_to
            .map(|i| (e.packages[i as usize].version.as_str(), i))
    };
    assert_eq!(target("rand 0.7.3"), Some(("0.7.3", 3)));
    assert_eq!(target("rand 0.8.5"), Some(("0.8.5", 4)));
    assert_eq!(target("serde"), Some(("1.0.193", 5)));
    assert_eq!(target("dup 1.0.0"), Some(("1.0.0", 1)));
    assert_eq!(target("unknown"), None);
    let serde = e.requirements.iter().find(|r| r.name == "serde").unwrap();
    assert_eq!(
        (serde.reference_kind, serde.resolution),
        (None, Some(Resolution::LockfileName))
    );
    assert_eq!(
        e.requirements
            .iter()
            .find(|r| r.name == "rand")
            .unwrap()
            .reference_kind,
        Some(ReferenceKind::Version)
    );
}

#[test]
fn lock_v3_without_dependencies_and_unsupported_versions() {
    let lock = RustParser
        .parse_lockfile(
            "Cargo.lock",
            "version = 3\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n",
            &crate::Isolated,
        )
        .unwrap();
    assert_eq!(
        (lock.version.as_deref(), lock.evidence.packages.len()),
        (Some("v3"), 1)
    );
    for content in [
        "version = 2\n",
        "[[package]]\nname = \"foo\"\nversion = \"1.0.0\"\n",
    ] {
        assert!(matches!(
            RustParser.parse_lockfile("Cargo.lock", content, &crate::Isolated),
            Err(DepParseError::UnsupportedFormatVersion { .. })
        ));
    }
    assert!(matches!(
        RustParser.parse_lockfile(
            "Cargo.lock",
            "version = 4\n[[package]]\nname = \"a\"\n",
            &crate::Isolated
        ),
        Err(DepParseError::Structure { .. })
    ));
}

#[test]
fn cargo_exact_requirements_use_the_equals_operator() {
    assert!(cargo_exact("=1.2.3") && cargo_exact("= 1.0.0-alpha.1"));
    for range in ["1.2.3", "^1.2.3", "~1", "=1.2", "*", ""] {
        assert!(!cargo_exact(range), "{range}");
    }
}

#[test]
fn test_published_packages() {
    let content = "[package]\nname = \"corfedo-deps\"\nversion = \"0.1.0\"\n";
    let parser = RustParser;
    let pkgs = parser.published_packages("Cargo.toml", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "corfedo-deps");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Cargo);
}

#[test]
fn test_target_specific_deps() {
    let content = r#"
[package]
name = "my-app"
version = "0.1.0"

[target.'cfg(windows)'.dependencies]
winapi = "0.3"

[target.'cfg(unix)'.dev-dependencies]
nix = "0.27"
"#;
    let parser = RustParser;
    let edges = parser.parse_manifest("Cargo.toml", content).unwrap();
    assert_eq!(edges.len(), 2);

    let winapi = edges.iter().find(|e| e.to.name == "winapi").unwrap();
    assert_eq!(winapi.dep_kind, DepKind::Runtime);

    let nix = edges.iter().find(|e| e.to.name == "nix").unwrap();
    assert_eq!(nix.dep_kind, DepKind::Dev);
}

const WORKSPACE_ROOT: &str = r#"[workspace]
members = ["crates/*"]

[workspace.dependencies]
json = { package = "serde_json", version = "1.0" }
local = { path = "libs/local" }
plain = "2"
"#;

const WORKSPACE_MEMBER: &str = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
json = { workspace = true }
local = { workspace = true }
plain = { workspace = true, features = ["x"] }
missing = { workspace = true }
own = "3"
"#;

fn member_requirements(
    path: &str,
    content: &str,
    files: &[(&str, &str)],
) -> Vec<crate::payload::Requirement> {
    let mut evidence = RustParser
        .parse_manifest_in(path, content, &crate::checkout::Files(files))
        .unwrap();
    crate::spec::complete(&mut evidence);
    evidence.requirements
}

#[test]
fn a_workspace_dependency_takes_its_package_source_and_version_from_the_root() {
    let files = [
        ("Cargo.toml", WORKSPACE_ROOT),
        ("crates/app/Cargo.toml", WORKSPACE_MEMBER),
    ];
    let requirements = member_requirements("crates/app/Cargo.toml", WORKSPACE_MEMBER, &files);
    let named = |name: &str| requirements.iter().find(|r| r.name == name).unwrap();
    let json = named("serde_json");
    assert_eq!(
        (
            json.constraint.as_str(),
            json.source_kind,
            json.reference_kind,
            json.supplied
                .as_ref()
                .map(|s| (s.value.as_str(), s.path.as_str()))
        ),
        (
            "",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Range),
            Some(("1.0", "Cargo.toml"))
        )
    );
    let local = named("local");
    assert_eq!(
        (
            local.source_kind,
            local.source.as_deref(),
            local.supplied.is_none()
        ),
        (Some(SourceKind::Local), Some("libs/local"), true)
    );
    assert_eq!(named("plain").supplied.as_ref().unwrap().value, "2");
    assert_eq!(
        named("missing").gap.as_ref().map(|g| g.kind),
        Some(crate::payload::GapKind::Empty)
    );
    assert!(named("own").supplied.is_none());

    // Without the root in the checkout, nothing is inherited.
    let isolated = member_requirements("crates/app/Cargo.toml", WORKSPACE_MEMBER, &[]);
    assert!(
        isolated
            .iter()
            .any(|r| r.name == "json" && r.supplied.is_none())
    );
}

#[test]
fn package_workspace_names_the_root_and_a_manifest_without_a_workspace_table_is_passed() {
    let member = WORKSPACE_MEMBER.replace(
        "version = \"0.1.0\"\n",
        "version = \"0.1.0\"\nworkspace = \"../../ws\"\n",
    );
    let files = [
        ("ws/Cargo.toml", WORKSPACE_ROOT),
        ("tools/app/Cargo.toml", member.as_str()),
    ];
    let requirements = member_requirements("tools/app/Cargo.toml", &member, &files);
    assert!(requirements.iter().any(|r| {
        r.name == "serde_json"
            && r.supplied
                .as_ref()
                .is_some_and(|s| s.path == "ws/Cargo.toml")
    }));

    let nested = [
        ("Cargo.toml", WORKSPACE_ROOT),
        (
            "crates/Cargo.toml",
            "[package]\nname = \"group\"\nversion = \"0.1.0\"\n",
        ),
        ("crates/app/Cargo.toml", WORKSPACE_MEMBER),
    ];
    let requirements = member_requirements("crates/app/Cargo.toml", WORKSPACE_MEMBER, &nested);
    assert!(requirements.iter().any(|r| r.name == "serde_json"));
}

#[test]
fn every_matched_workspace_member_states_its_directory() {
    let lock = r#"
version = 4

[[package]]
name = "a"
version = "0.1.0"

[[package]]
name = "b"
version = "0.1.0"

[[package]]
name = "b"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    let files = [
        ("ws/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        (
            "ws/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
        ),
        (
            "ws/b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.2.0\"\n",
        ),
        ("ws/Cargo.lock", lock),
    ];
    let evidence = RustParser
        .parse_lockfile("ws/Cargo.lock", lock, &crate::checkout::Files(&files))
        .unwrap()
        .evidence;
    let directories: Vec<_> = evidence
        .packages
        .iter()
        .map(|p| p.directory.as_deref())
        .collect();
    // b's manifest version does not match the lock, so directness is unknown, but a still states its directory.
    assert_eq!(directories, [Some("ws/a"), None, None]);
    assert!(evidence.packages.iter().all(|p| p.is_direct.is_none()));
}

#[test]
fn path_crates_that_are_not_members_state_their_directory() {
    // Excluded vendored crates of a workspace, reached through `[workspace.dependencies]` and a plain path.
    let lock = r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = ["vendored"]

[[package]]
name = "vendored"
version = "2.0.0"
dependencies = ["helper", "serde"]

[[package]]
name = "helper"
version = "0.1.0"

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;
    let files = [
        (
            "ws/Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\nexclude = [\"vendor/vendored\"]\n\n[workspace.dependencies]\nvendored = { path = \"vendor/vendored\" }\n",
        ),
        (
            "ws/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nvendored = { workspace = true }\n",
        ),
        (
            "ws/vendor/vendored/Cargo.toml",
            "[package]\nname = \"vendored\"\nversion = \"2.0.0\"\n\n[dependencies]\nhelper = { path = \"../../../helper\" }\nmissing = { path = \"../missing\" }\n",
        ),
        (
            "helper/Cargo.toml",
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
        ),
        ("ws/Cargo.lock", lock),
    ];
    let evidence = RustParser
        .parse_lockfile("ws/Cargo.lock", lock, &crate::checkout::Files(&files))
        .unwrap()
        .evidence;
    let stated: Vec<_> = evidence
        .packages
        .iter()
        .map(|p| (p.directory.as_deref(), p.is_direct))
        .collect();
    // Only the member's requirements are direct; a path crate's requirements stay transitive, and a path crate whose
    // manifest is missing leaves the workspace established.
    assert_eq!(
        stated,
        [
            (Some("ws/app"), Some(false)),
            (Some("ws/vendor/vendored"), Some(true)),
            (Some("helper"), Some(false)),
            (None, Some(false)),
        ]
    );
}

#[test]
fn path_crates_of_a_root_without_a_workspace_table_state_their_directory() {
    // Two versions of one name, told apart by version.
    let lock = r#"
version = 4

[[package]]
name = "root"
version = "0.1.0"
dependencies = ["dup 0.1.0", "dup 0.2.0", "macros"]

[[package]]
name = "dup"
version = "0.1.0"

[[package]]
name = "dup"
version = "0.2.0"

[[package]]
name = "macros"
version = "0.1.0"
dependencies = ["inner"]

[[package]]
name = "inner"
version = "0.3.0"
"#;
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"root\"\nversion = \"0.1.0\"\n\n[dependencies]\nd1 = { package = \"dup\", path = \"dep-v1\" }\nd2 = { package = \"dup\", path = \"dep-v2\" }\nmacros = { path = \"./macros\" }\n",
        ),
        (
            "dep-v1/Cargo.toml",
            "[package]\nname = \"dup\"\nversion = \"0.1.0\"\n",
        ),
        (
            "dep-v2/Cargo.toml",
            "[package]\nname = \"dup\"\nversion = \"0.2.0\"\n",
        ),
        (
            "macros/Cargo.toml",
            "[package]\nname = \"macros\"\nversion = \"0.1.0\"\n\n[dependencies]\ninner = { path = \"inner\", version = \"=0.3.0\" }\n",
        ),
        (
            "macros/inner/Cargo.toml",
            "[package]\nname = \"inner\"\nversion = \"0.3.0\"\n",
        ),
        ("Cargo.lock", lock),
    ];
    let evidence = RustParser
        .parse_lockfile("Cargo.lock", lock, &crate::checkout::Files(&files))
        .unwrap()
        .evidence;
    let stated: Vec<_> = evidence
        .packages
        .iter()
        .map(|p| (p.directory.as_deref(), p.is_direct))
        .collect();
    assert_eq!(
        stated,
        [
            (Some(""), Some(false)),
            (Some("dep-v1"), Some(true)),
            (Some("dep-v2"), Some(true)),
            (Some("macros"), Some(true)),
            (Some("macros/inner"), Some(false)),
        ]
    );
}
