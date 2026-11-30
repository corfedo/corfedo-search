use super::*;
use crate::{DepRegistry, FileKind, FileOutcome, Isolated};

fn extract(path: &str, content: &str) -> crate::registry::Extraction {
    DepRegistry::new()
        .extract_file(path, content, &Isolated)
        .unwrap()
}

#[test]
fn recognizes_only_project_and_plugin_manifest_basenames() {
    let registry = DepRegistry::new();
    for stem in ["Pulumi", "PulumiPlugin"] {
        for extension in ["yaml", "yml", "json"] {
            let path = format!("infra/components/{stem}.{extension}");
            let file = registry.recognize(&path).unwrap();
            assert_eq!(file.ecosystem, Ecosystem::Pulumi);
            assert_eq!(file.kind, FileKind::Manifest);
            assert_eq!(
                file.format,
                if stem == "Pulumi" {
                    "pulumi-project"
                } else {
                    "pulumi-plugin"
                }
            );
            let content = if extension == "json" {
                r#"{"packages":{"networking":"https://github.com/acme/networking@v1.3.0"}}"#
            } else {
                "packages:\n  networking: https://github.com/acme/networking@v1.3.0\n"
            };
            assert_eq!(
                extract(&path, content).result.unwrap().requirements.len(),
                1
            );
        }
    }
    for path in [
        "pulumi.yaml",
        "Pulumi.dev.yaml",
        "infra/Pulumi.production.json",
        "PulumiPlugin.yaml.bak",
        "PulumiPolicy.yaml",
        "schema.json",
    ] {
        assert!(!registry.recognizes(path), "{path}");
    }
}

#[test]
fn git_requirements_retain_declared_keys_subpaths_and_requested_refs() {
    let full_commit = "0123456789abcdef0123456789abcdef01234567";
    let sha256_commit = "a".repeat(64);
    let content = format!(
        "packages:\n  alias: https://github.com/acme/networking.git/components/shared@v1.3.0\n  commit: {{source: 'git://git.example/acme/networking.git/pkg', version: '{full_commit}'}}\n  sha256: https://github.com/acme/networking@{sha256_commit}\n  short: github.com/acme/networking@0123456\n  unpinned: https://github.com/acme/networking\n"
    );
    let e = extract("Pulumi.yaml", &content).result.unwrap();
    assert_eq!(e.requirements.len(), 5);
    let alias = &e.requirements[0];
    assert_eq!(alias.name, "alias");
    assert_eq!(alias.namespace, None);
    assert_eq!(alias.constraint, "v1.3.0");
    assert_eq!(
        alias.source.as_deref(),
        Some("https://github.com/acme/networking.git/components/shared")
    );
    assert_eq!(alias.reference.as_deref(), Some("v1.3.0"));
    assert_eq!(alias.reference_kind, Some(ReferenceKind::Symbolic));
    assert_eq!(e.requirements[1].reference.as_deref(), Some(full_commit));
    assert_eq!(
        e.requirements[1].reference_kind,
        Some(ReferenceKind::Commit)
    );
    assert_eq!(
        e.requirements[2].reference_kind,
        Some(ReferenceKind::Commit)
    );
    assert_eq!(
        e.requirements[3].reference_kind,
        Some(ReferenceKind::Symbolic)
    );
    assert_eq!(
        e.requirements[3].source.as_deref(),
        Some("https://github.com/acme/networking")
    );
    assert_eq!(e.requirements[4].constraint, "");
    assert_eq!(e.requirements[4].reference, None);
    assert_eq!(e.requirements[4].reference_kind, None);
    assert!(e.requirements.iter().all(|r| {
        r.ecosystem == Ecosystem::Pulumi
            && r.source_kind == Some(SourceKind::Git)
            && r.dep_kind == Some(DepKind::Runtime)
            && r.from.is_none()
            && r.resolved_to.is_none()
            && r.resolution.is_none()
    }));
    assert!(e.packages.is_empty() && e.published.is_empty() && e.hashes.is_empty());
}

#[test]
fn local_paths_are_retained_without_checkout_access() {
    for source in [
        ".",
        "..",
        "./components/shared",
        "../../outside-checkout",
        "/opt/providers/shared",
        "../path with spaces",
        r"C:\providers\shared",
        "D:/providers/shared",
        r"..\components\shared",
        r"\\server\providers\shared",
    ] {
        let content = serde_json::json!({"packages": {"shared": {"source": source}}}).to_string();
        let e = extract("PulumiPlugin.json", &content).result.unwrap();
        let r = &e.requirements[0];
        assert_eq!(r.source_kind, Some(SourceKind::Local), "{source}");
        assert_eq!(r.source.as_deref(), Some(source));
        assert_eq!(r.reference_kind, Some(ReferenceKind::Location));
        assert_eq!(r.reference, None);
        assert_eq!(r.constraint, "");
    }
}

#[test]
fn source_credentials_query_and_fragment_do_not_enter_evidence() {
    let content = r#"
packages:
  shared:
    source: https://user:secret@git.example/acme/repo.git/pkg?token=hidden#private
    version: v1.3.0
"#;
    let e = extract("Pulumi.yaml", content).result.unwrap();
    assert_eq!(
        e.requirements[0].source.as_deref(),
        Some("https://git.example/acme/repo.git/pkg")
    );
    let serialized = serde_json::to_string(&e.requirements).unwrap();
    for secret in ["user", "secret", "hidden", "private"] {
        assert!(!serialized.contains(secret), "{serialized}");
    }
}

#[test]
fn unsupported_declarations_reject_the_whole_file_without_partial_evidence() {
    for spec in [
        "terraform-provider@1.4.0",
        "aws@6.0.0",
        "acme/shared@1.0.0",
        "{source: terraform-provider, version: 1.4.0, parameters: [hashicorp/random, 3.7.1]}",
        "{source: https://github.com/acme/pkg, parameters: []}",
        "{source: https://github.com/acme/pkg, checksums: {linux-amd64: abcd}}",
        "{source: https://github.com/acme/pkg, pluginDownloadURL: https://plugins.example}",
        "{source: https://github.com/acme/pkg, extensions: [x]}",
        "{source: https://github.com/acme/pkg, futureOption: true}",
        "{source: ./components/shared, version: 1.0.0}",
        "https://github.com",
        "ssh://git@example.com/acme/repo",
        "http://git.example/acme/repo",
        "https://github.com/acme/repo@v1@extra",
    ] {
        let content = format!(
            "packages:\n  valid: https://github.com/acme/valid@v1.0.0\n  unsupported: {spec}\n"
        );
        let failure = extract("Pulumi.yaml", &content).result.unwrap_err();
        assert_eq!(failure.outcome, FileOutcome::UnsupportedFormat, "{spec}");
        assert_eq!(failure.code, Some("package-form"), "{spec}");
    }
}

#[test]
fn malformed_syntax_structure_and_unstorable_values_are_reported() {
    for (path, content, code) in [
        ("Pulumi.yaml", "packages: [", "syntax"),
        ("Pulumi.json", "{packages: {}}", "syntax"),
        ("Pulumi.yaml", "[]", "structure"),
        ("Pulumi.yaml", "packages: []", "structure"),
        ("Pulumi.yaml", "packages: {1: ./shared}", "structure"),
        ("Pulumi.yaml", "packages: {'': ./shared}", "structure"),
        ("Pulumi.yaml", "packages: {x: null}", "structure"),
        ("Pulumi.yaml", "packages: {x: 42}", "structure"),
        ("Pulumi.yaml", "packages: {x: {version: v1}}", "structure"),
        ("Pulumi.yaml", "packages: {x: {source: 42}}", "structure"),
        (
            "Pulumi.yaml",
            "packages: {x: {source: ./shared, version: 42}}",
            "structure",
        ),
        ("Pulumi.yaml", "packages: {x: ''}", "structure"),
        (
            "Pulumi.yaml",
            "packages: {x: 'https://[broken/repo'}",
            "invalid-value",
        ),
        (
            "Pulumi.yaml",
            "packages: {x: \"https://git.example/a\\nb\"}",
            "invalid-value",
        ),
    ] {
        let failure = extract(path, content).result.unwrap_err();
        assert_eq!(failure.outcome, FileOutcome::Malformed, "{content}");
        assert_eq!(failure.code, Some(code), "{content}");
    }
    let content = format!(
        "packages:\n  x: https://github.com/acme/pkg@{}\n",
        "a".repeat(1025)
    );
    assert_eq!(
        extract("Pulumi.yaml", &content).result.unwrap_err().code,
        Some("invalid-value")
    );
}

#[test]
fn application_and_plugin_names_do_not_publish_packages() {
    for content in [
        "name: application\nruntime: nodejs\n",
        "runtime: python\n",
        "name: application\npackages: {}\n",
        "name: application\npackages: null\n",
    ] {
        for path in ["Pulumi.yaml", "PulumiPlugin.yaml"] {
            let e = extract(path, content).result.unwrap();
            assert!(e.requirements.is_empty() && e.packages.is_empty() && e.published.is_empty());
        }
    }
}
