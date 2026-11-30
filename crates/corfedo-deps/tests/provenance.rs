//! Reference provenance, recorded hashes, sanitization and the outcomes of `go.sum` and `.terraform.lock.hcl`.
use corfedo_deps::*;

fn extract(path: &str, content: &str) -> Result<FileEvidence, Failure> {
    DepRegistry::new()
        .extract_file(path, content, &corfedo_deps::Isolated)
        .unwrap()
        .result
}

fn failure(path: &str, content: &str) -> (FileOutcome, Option<&'static str>) {
    let f = extract(path, content).unwrap_err();
    (f.outcome, f.code)
}

const MALFORMED: FileOutcome = FileOutcome::Malformed;
const UNSUPPORTED: FileOutcome = FileOutcome::UnsupportedFormat;

#[test]
fn go_sum_outcomes() {
    assert_eq!(
        failure("go.sum", "github.com/x/lib v1.0.0\n"),
        (MALFORMED, Some("syntax"))
    );
    assert_eq!(
        failure("go.sum", "github.com/x/lib v1.0.0 abc=\n"),
        (MALFORMED, Some("syntax"))
    );
    assert_eq!(
        failure("go.sum", "github.com/x/lib v1.0.0 h2:abc=\n"),
        (UNSUPPORTED, Some("hash-scheme"))
    );
    let empty = extract("go.sum", "").unwrap();
    assert!(empty.hashes.is_empty() && empty.packages.is_empty());
    let r = DepRegistry::new().recognize("a/go.sum").unwrap();
    assert_eq!((r.kind, r.format), (FileKind::Checksums, "go-sum"));
}

#[test]
fn terraform_lock_outcomes() {
    let block =
        |body: &str| format!("provider \"registry.terraform.io/hashicorp/aws\" {{\n{body}\n}}\n");
    let cases = [
        (block("version = \"5.0.0"), (MALFORMED, Some("syntax"))),
        (
            block("version = \"5.0.0\"\nhashes = [\"h1:a\""),
            (MALFORMED, Some("syntax")),
        ),
        (
            "provider \"x\" {\n version = \"1\"\n".into(),
            (MALFORMED, Some("syntax")),
        ),
        ("module \"x\" {}\n".into(), (MALFORMED, Some("structure"))),
        (
            block("version = \"5.0.0\"\nsource = \"x\""),
            (MALFORMED, Some("structure")),
        ),
        (
            block("constraints = \"~> 5.0\""),
            (MALFORMED, Some("structure")),
        ),
        (
            block("version = \"${var.v}\""),
            (MALFORMED, Some("structure")),
        ),
        (block("version = \"5\\n\""), (MALFORMED, Some("structure"))),
        (
            block("version = \"5\"\nversion = \"6\""),
            (MALFORMED, Some("structure")),
        ),
        (
            block("version = \"5\"\nhashes = [\"h1:a\"]") + &block("version = \"5\""),
            (MALFORMED, Some("structure")),
        ),
        (
            block("version = \"5\"\nhashes = [\"h2:a\"]"),
            (UNSUPPORTED, Some("hash-scheme")),
        ),
    ];
    for (content, expected) in cases {
        assert_eq!(
            failure(".terraform.lock.hcl", &content),
            expected,
            "{content}"
        );
    }
    let parsed = extract(
        ".terraform.lock.hcl",
        "/* c */ provider \"registry.terraform.io/hashicorp/aws\" { // c\n version = \"5.0.0\" constraints = \"5.0.0\"\n hashes = [\"h1:a\", \"zh:b\",] }",
    )
    .unwrap();
    assert_eq!(
        parsed.packages[0].source.as_deref(),
        Some("registry.terraform.io")
    );
    assert_eq!(parsed.packages[0].is_direct, None);
    assert!(parsed.requirements.is_empty());
    assert_eq!(
        parsed.hashes.iter().map(|h| h.kind).collect::<Vec<_>>(),
        [HashKind::TerraformH1, HashKind::TerraformZip]
    );
}

#[test]
fn an_unparseable_url_makes_the_file_invalid() {
    assert_eq!(
        failure(
            "package.json",
            r#"{"dependencies":{"a":"https://[bad/x.tgz"}}"#
        ),
        (MALFORMED, Some("invalid-value"))
    );
    assert_eq!(
        failure(
            "Cargo.lock",
            "version = 4\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsource = \"git+https://[bad#abc\"\n"
        ),
        (MALFORMED, Some("invalid-value"))
    );
}

/// Every emitted string of every row, for credential checks.
fn strings(e: &FileEvidence) -> Vec<String> {
    let mut out = Vec::new();
    for p in &e.packages {
        out.extend([p.name.clone(), p.version.clone()]);
        out.extend(
            p.location
                .iter()
                .chain(&p.source)
                .chain(&p.reference)
                .cloned(),
        );
    }
    for r in &e.requirements {
        out.extend([r.name.clone(), r.constraint.clone()]);
        out.extend(r.source.iter().chain(&r.reference).cloned());
    }
    out
}

fn assert_clean(e: &FileEvidence) {
    for s in strings(e) {
        assert!(
            !s.contains("secret") && !s.contains("token") && !s.contains("user"),
            "{s}"
        );
    }
}

#[test]
fn userinfo_and_queries_are_removed_from_every_field() {
    let npm = extract(
        "package.json",
        r#"{"dependencies":{"a":"git+https://user:secret@github.com/x/a.git?token=t#main","b":"https://user:secret@host.example/b.tgz?token=t"}}"#,
    )
    .unwrap();
    assert_clean(&npm);
    assert_eq!(
        npm.requirements[0].constraint,
        "git+https://github.com/x/a.git#main"
    );
    assert_eq!(
        npm.requirements[0].source.as_deref(),
        Some("git+https://github.com/x/a.git")
    );
    assert_eq!(npm.requirements[0].reference.as_deref(), Some("main"));

    let yarn = extract(
        "yarn.lock",
        "# yarn lockfile v1\n\n\"b@https://user:secret@host.example/b.tgz?token=t\":\n  version \"1.0.0\"\n  resolved \"https://user:secret@host.example/b.tgz?token=t#0123456789abcdef0123456789abcdef01234567\"\n",
    )
    .unwrap();
    assert_clean(&yarn);
    assert_eq!(
        yarn.packages[0].location.as_deref(),
        Some("b@https://host.example/b.tgz")
    );

    // A query that carries the git reference is copied to the reference before it is removed.
    let cargo = extract(
        "Cargo.lock",
        "version = 4\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nsource = \"git+https://user:secret@github.com/x/a?branch=dev&token=t\"\n",
    )
    .unwrap();
    assert_clean(&cargo);
    let a = &cargo.packages[0];
    assert_eq!(a.source.as_deref(), Some("git+https://github.com/x/a"));
    assert_eq!(
        (a.reference_kind, a.reference.as_deref()),
        (Some(ReferenceKind::Symbolic), Some("dev"))
    );

    let cargo_toml = extract(
        "Cargo.toml",
        "[dependencies]\na = { git = \"https://user:secret@github.com/x/a?token=t\", branch = \"dev\" }\n",
    )
    .unwrap();
    assert_clean(&cargo_toml);

    let tf = extract(
        "main.tf",
        "module \"m\" {\n  source = \"git::https://user:secret@example.com/m.git?ref=v1&token=t\"\n}\n",
    )
    .unwrap();
    assert_clean(&tf);
    let m = &tf.requirements[0];
    assert_eq!(
        (m.name.as_str(), m.constraint.as_str()),
        ("example.com/m", "v1")
    );
    assert_eq!(m.source.as_deref(), Some("https://example.com/m.git"));

    let scp = extract(
        "main.tf",
        "module \"m\" {\n  source = \"git@github.com:x/m.git?ref=v2\"\n}\n",
    )
    .unwrap();
    assert_eq!(
        scp.requirements[0].source.as_deref(),
        Some("github.com:x/m.git")
    );
    assert_eq!(scp.requirements[0].name, "github.com/x/m");
}

#[test]
fn npm_specifiers_follow_the_package_json_grammar() {
    let commit = "4c129667b24f3d6a0e9e2d1c8a8b4b3e7f6a1e88";
    let cases = [
        (
            "1.2.3",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Version),
            None,
        ),
        (
            "=v1.2.3",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Version),
            None,
        ),
        (
            ">= 1.2 < 2 || 3.x",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Range),
            None,
        ),
        (
            "1.0.0 - 2.0.0",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Range),
            None,
        ),
        (
            "",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Range),
            None,
        ),
        (
            "latest",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Symbolic),
            None,
        ),
        (
            "npm:@scope/x@^1",
            Some(SourceKind::Registry),
            Some(ReferenceKind::Range),
            None,
        ),
        (
            "org/repo",
            Some(SourceKind::Git),
            Some(ReferenceKind::Symbolic),
            None,
        ),
        (
            "github:org/repo#abc1234",
            Some(SourceKind::Git),
            Some(ReferenceKind::Symbolic),
            Some("abc1234"),
        ),
        (
            &format!("git://host.example/r.git#{commit}"),
            Some(SourceKind::Git),
            Some(ReferenceKind::Commit),
            Some(commit),
        ),
        (
            "link:../x",
            Some(SourceKind::Local),
            Some(ReferenceKind::Location),
            None,
        ),
        (
            "workspace:^1.0.0",
            Some(SourceKind::Local),
            Some(ReferenceKind::Location),
            None,
        ),
        ("not a range", None, None, None),
    ];
    for (spec, source_kind, reference_kind, reference) in cases {
        let e = extract(
            "package.json",
            &format!(r#"{{"dependencies":{{"a":"{spec}"}}}}"#),
        )
        .unwrap();
        let r = &e.requirements[0];
        assert_eq!(
            (r.source_kind, r.reference_kind, r.reference.as_deref()),
            (source_kind, reference_kind, reference),
            "{spec}"
        );
    }
}

#[test]
fn yarn_berry_patch_locators_and_pnpm_resolutions() {
    let berry = extract(
        "yarn.lock",
        "__metadata:\n  version: 8\n\n\"a@patch:a@npm%3A1.0.0#./p.patch::version=1.0.0&hash=x\":\n  version: 1.0.0\n  resolution: \"a@patch:a@npm%3A1.0.0#./p.patch::version=1.0.0&hash=x\"\n\n\"b@file:../b\":\n  version: 0.0.0\n  resolution: \"b@file:../b#../b::hash=y&locator=app%40workspace%3A.\"\n",
    )
    .unwrap();
    assert_eq!(berry.packages[0].source_kind, Some(SourceKind::Registry));
    let b = &berry.packages[1];
    assert_eq!(
        (b.source_kind, b.source.as_deref(), b.reference_kind),
        (
            Some(SourceKind::Local),
            Some("file:../b"),
            Some(ReferenceKind::Location)
        )
    );

    let pnpm = extract(
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      g:\n        specifier: github:x/g\n        version: https://codeload.github.com/x/g/tar.gz/abc\n      r:\n        specifier: git+https://github.com/x/r.git\n        version: git+https://github.com/x/r.git#0123456789abcdef0123456789abcdef01234567\npackages:\n  g@https://codeload.github.com/x/g/tar.gz/abc:\n    resolution: {tarball: https://codeload.github.com/x/g/tar.gz/abc}\n  r@git+https://github.com/x/r.git#0123456789abcdef0123456789abcdef01234567:\n    resolution: {type: git, repo: 'https://github.com/x/r.git', commit: 0123456789abcdef0123456789abcdef01234567}\nsnapshots:\n  g@https://codeload.github.com/x/g/tar.gz/abc: {}\n  r@git+https://github.com/x/r.git#0123456789abcdef0123456789abcdef01234567: {}\n",
    )
    .unwrap();
    let kinds: Vec<_> = pnpm
        .packages
        .iter()
        .map(|p| (p.source_kind, p.reference_kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (Some(SourceKind::Url), Some(ReferenceKind::Location)),
            (Some(SourceKind::Git), Some(ReferenceKind::Commit)),
        ]
    );
}

#[test]
fn requirements_txt_lines_without_a_name_are_not_requirements() {
    let e = extract(
        "requirements.txt",
        "-r base.txt\n-e .\n--index-url https://user:secret@pypi.example/simple\nhttps://example.org/a.whl\n./pkg\npkg-1.0-py3-none-any.whl\nreq==1.0 --hash sha256:ab \\\n  --hash=sha256:cd # c\nother == 2.*\n",
    )
    .unwrap();
    let names: Vec<_> = e.requirements.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["req", "other"]);
    assert_eq!(
        e.requirements[0].reference_kind,
        Some(ReferenceKind::Version)
    );
    assert_eq!(e.requirements[1].reference_kind, Some(ReferenceKind::Range));
    assert_eq!(
        e.hashes
            .iter()
            .map(|h| (h.requirement, h.value.as_str()))
            .collect::<Vec<_>>(),
        [(Some(0), "sha256:ab"), (Some(0), "sha256:cd")]
    );
}

#[test]
fn github_actions_recognition_is_path_aware() {
    let r = DepRegistry::new();
    for (path, format) in [
        (".github/workflows/ci.yml", "github-workflow"),
        (".github/workflows/release.yaml", "github-workflow"),
        (".github/workflows/action.yml", "github-workflow"),
        ("action.yml", "github-action"),
        ("tools/setup/action.yaml", "github-action"),
        (".github/actions/build/action.yml", "github-action"),
    ] {
        let recognized = r.recognize(path).unwrap();
        assert_eq!(
            (recognized.ecosystem, recognized.kind, recognized.format),
            (Ecosystem::GithubActions, FileKind::Manifest, format),
            "{path}"
        );
    }
    for path in [
        "sub/.github/workflows/x.yml",
        ".github/workflows/nested/x.yml",
        ".github/ci.yml",
        "workflows/ci.yml",
        "ci.yml",
    ] {
        assert!(!r.recognizes(path), "{path}");
    }
}

#[test]
fn github_actions_outcomes() {
    let workflow = ".github/workflows/ci.yml";
    assert_eq!(failure(workflow, "jobs: [\n"), (MALFORMED, Some("syntax")));
    assert_eq!(
        failure(workflow, "on: push\n"),
        (MALFORMED, Some("structure"))
    );
    assert_eq!(
        failure("action.yml", "name: x\n"),
        (MALFORMED, Some("structure"))
    );
    assert_eq!(
        failure(workflow, "jobs:\n  a:\n    uses: ${{ inputs.w }}\n"),
        (UNSUPPORTED, Some("uses-form"))
    );
    let empty = extract(workflow, "jobs:\n  a:\n    runs-on: x\n").unwrap();
    assert!(empty.requirements.is_empty() && empty.packages.is_empty());
}

#[test]
fn gradle_version_catalog_outcomes() {
    let registry = DepRegistry::new();
    for path in [
        "gradle/libs.versions.toml",
        "tools/build/gradle/test.versions.toml",
    ] {
        let r = registry.recognize(path).unwrap();
        assert_eq!(
            (r.ecosystem, r.kind, r.format),
            (
                Ecosystem::Gradle,
                FileKind::Versions,
                "gradle-version-catalog"
            )
        );
    }
    assert!(registry.recognize("libs.versions.toml").is_none());
    assert!(registry.recognize("config/libs.versions.toml").is_none());
    let evidence = extract(
        "gradle/libs.versions.toml",
        "[libraries]\nguava = \"com.google.guava:guava:32.1.3-jre\"\n",
    )
    .unwrap();
    assert_eq!(evidence, FileEvidence::default());
    assert_eq!(
        failure("gradle/libs.versions.toml", "[libraries\n"),
        (MALFORMED, Some("syntax"))
    );
    assert_eq!(
        failure("gradle/libs.versions.toml", "[libraries]\nguava = 3\n"),
        (MALFORMED, Some("structure"))
    );
}
