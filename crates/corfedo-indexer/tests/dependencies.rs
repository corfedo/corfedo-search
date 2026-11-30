mod support;
use corfedo_deps::{FileOutcome, MAX_DEPENDENCY_FILE_BYTES};
use corfedo_indexer::*;
use corfedo_model::DatasetStatus;
use support::*;

fn outcomes(d: &Dependencies) -> Vec<(&str, FileOutcome, Option<&str>)> {
    d.files
        .iter()
        .map(|f| (f.path.as_str(), f.outcome, f.code.as_deref()))
        .collect()
}

#[test]
fn unreadable_dependency_files_reduce_coverage_and_the_build_succeeds() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "src/lib.rs", "fn served() {}\n");
    write(src.path(), "malformed/package.json", "{broken");
    std::fs::create_dir_all(src.path().join("binary")).unwrap();
    std::fs::write(src.path().join("binary/Cargo.toml"), [0x5b, 0xff, 0xfe]).unwrap();
    write(
        src.path(),
        "old/package-lock.json",
        r#"{"lockfileVersion": 1}"#,
    );
    write(
        src.path(),
        "large/composer.json",
        &format!(r#"{{"name":"a/b","x":"{}"}}"#, "x".repeat(200)),
    );
    write(
        src.path(),
        "ok/go.mod",
        "module example.org/ok\nrequire example.org/dep v1.0.0\n",
    );
    let mut o = options(dest.path());
    o.exclusions.max_dependency_file_bytes = 100;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert!(paths(&out).contains(&"src/lib.rs".to_string()));
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Complete);
    let d = deps(&out);
    assert_eq!(d.schema_version, corfedo_deps::SCHEMA_VERSION);
    assert_eq!(
        outcomes(&d),
        [
            ("binary/Cargo.toml", FileOutcome::NotUtf8, None),
            ("large/composer.json", FileOutcome::Oversized, None),
            (
                "malformed/package.json",
                FileOutcome::Malformed,
                Some("syntax")
            ),
            ("ok/go.mod", FileOutcome::Parsed, None),
            (
                "old/package-lock.json",
                FileOutcome::UnsupportedFormat,
                Some("lockfile-version")
            ),
        ]
    );
    // Only the parsed file has evidence.
    assert_eq!(d.requirements.len(), 1);
    assert_eq!(d.requirements[0].file, 3);
    d.validate().unwrap();
}

#[test]
fn a_dependency_file_excluded_by_policy_in_a_visited_directory_is_recorded() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "Cargo.toml",
        "[package]\nname='app'\nversion='1.0.0'\n",
    );
    write(src.path(), "Cargo.lock", "version = 4\n");
    write(
        src.path(),
        "vendor/lib/Cargo.toml",
        "[package]\nname='skipped'\n",
    );
    let mut o = options(dest.path());
    o.exclusions.include_dependency_files = false;
    o.exclusions.excludes.push("Cargo.lock".into());
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    // The lockfile matches a filename exclusion; the vendor tree is never visited.
    assert_eq!(
        outcomes(&deps(&out)),
        [
            ("Cargo.lock", FileOutcome::Excluded, None),
            ("Cargo.toml", FileOutcome::Parsed, None),
        ]
    );
}

#[test]
fn the_dependency_size_limit_is_separate_from_the_text_limit() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let padding = " ".repeat(2048);
    write(
        src.path(),
        "a/package.json",
        &format!(r#"{{"name":"a","dependencies":{{"x":"1.0.0"}}}}{padding}"#),
    );
    write(
        src.path(),
        "b/package.json",
        &format!(r#"{{"name":"b"}}{}"#, " ".repeat(512)),
    );
    let mut o = options(dest.path());
    o.exclusions.max_file_bytes = 1024;
    o.exclusions.max_dependency_file_bytes = 4096;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    // Over the text limit and within the dependency limit: parsed, not text-indexed.
    assert_eq!(paths(&out), ["b/package.json"]);
    assert_eq!(deps(&out).requirements[0].name, "x");
    o.exclusions.max_dependency_file_bytes = 600;
    let dest = tempfile::tempdir().unwrap();
    o.output = dest.path().into();
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    // Over the dependency limit and within the text limit: text-indexed, oversized for dependencies.
    assert_eq!(paths(&out), ["b/package.json"]);
    assert_eq!(
        outcomes(&deps(&out)),
        [
            ("a/package.json", FileOutcome::Oversized, None),
            ("b/package.json", FileOutcome::Parsed, None),
        ]
    );
    o.exclusions.max_dependency_file_bytes = MAX_DEPENDENCY_FILE_BYTES as u64 + 1;
    assert!(build(src.path(), &o, &Cancellation::default(), |_| {}).is_err());
}

fn npm_lock(prefix: &str, count: usize) -> String {
    let entries: Vec<String> = (0..count)
        .map(|i| format!(r#""node_modules/{prefix}-{i:06}":{{"version":"1.0.0"}}"#))
        .collect();
    format!(
        r#"{{"lockfileVersion":3,"packages":{{{}}}}}"#,
        entries.join(",")
    )
}

fn build_deps(src: &std::path::Path) -> Dependencies {
    let dest = tempfile::tempdir().unwrap();
    let out = build(src, &options(dest.path()), &Cancellation::default(), |_| {}).unwrap();
    deps(&out)
}

#[test]
fn lockfiles_are_admitted_whole_shallowest_first_then_by_path() {
    let src = tempfile::tempdir().unwrap();
    // Each lockfile's evidence is over half of the 16 MiB budget.
    write(
        src.path(),
        "a/b/package-lock.json",
        &npm_lock("first", 55_000),
    );
    write(
        src.path(),
        "b/package-lock.json",
        &npm_lock("second", 55_000),
    );
    write(
        src.path(),
        "c/package-lock.json",
        &npm_lock("third", 55_000),
    );
    write(
        src.path(),
        "d/package.json",
        r#"{"name":"small","dependencies":{"x":"^1"}}"#,
    );
    let d = build_deps(src.path());
    // The payload lists files in path order whatever order they were admitted in.
    assert_eq!(
        outcomes(&d),
        [
            ("a/b/package-lock.json", FileOutcome::BudgetExceeded, None),
            ("b/package-lock.json", FileOutcome::Parsed, None),
            ("c/package-lock.json", FileOutcome::BudgetExceeded, None),
            ("d/package.json", FileOutcome::Parsed, None),
        ]
    );
    assert_eq!(d.packages.len(), 55_000);
    assert!(d.packages.iter().all(|p| p.file == 1));
    assert!(d.packages.iter().all(|p| p.name.starts_with("second-")));
    assert_eq!(d.requirements.len(), 1);
    assert_eq!(d.requirements[0].file, 3);
}

#[test]
fn the_root_lockfile_is_admitted_before_a_nested_one_that_precedes_it_by_path() {
    let src = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "a/package-lock.json",
        &npm_lock("nested", 55_000),
    );
    write(src.path(), "package-lock.json", &npm_lock("root", 55_000));
    let d = build_deps(src.path());
    assert_eq!(
        outcomes(&d),
        [
            ("a/package-lock.json", FileOutcome::BudgetExceeded, None),
            ("package-lock.json", FileOutcome::Parsed, None),
        ]
    );
    assert!(d.packages.iter().all(|p| p.file == 1));
}

#[test]
fn a_manifest_after_lockfiles_that_use_up_the_budget_is_still_parsed() {
    let accounted = |path: &str, content: &str| {
        corfedo_deps::DepRegistry::new()
            .extract_file(path, content, &corfedo_deps::Isolated)
            .unwrap()
            .result
            .unwrap()
            .accounted_bytes()
    };
    let deps_list: Vec<String> = (0..200).map(|i| format!(r#""dep-{i:04}":"^1""#)).collect();
    let manifest = format!(
        r#"{{"name":"late","dependencies":{{{}}}}}"#,
        deps_list.join(",")
    );
    let manifest_bytes = accounted("z/package.json", &manifest);
    // Lockfile entries have fixed-width names, so its evidence grows by the same bytes per entry. Size it to leave
    // less than the manifest's evidence of the budget.
    let lock = |n| accounted("a/package-lock.json", &npm_lock("lock", n));
    let (small, large) = (lock(1_000), lock(2_000));
    let per_entry = (large - small) / 1_000;
    let base = small - 1_000 * per_entry;
    let count = (MAX_DEPENDENCY_EVIDENCE_BYTES - base - manifest_bytes / 2) / per_entry;
    let lockfile = npm_lock("lock", count);
    let lock_bytes = accounted("a/package-lock.json", &lockfile);
    assert!(lock_bytes <= MAX_DEPENDENCY_EVIDENCE_BYTES);
    assert!(lock_bytes + manifest_bytes > MAX_DEPENDENCY_EVIDENCE_BYTES);

    let src = tempfile::tempdir().unwrap();
    write(src.path(), "a/package-lock.json", &lockfile);
    write(src.path(), "z/package.json", &manifest);
    let d = build_deps(src.path());
    assert_eq!(
        outcomes(&d),
        [
            ("a/package-lock.json", FileOutcome::BudgetExceeded, None),
            ("z/package.json", FileOutcome::Parsed, None),
        ]
    );
    assert_eq!(d.requirements.len(), 200);
    assert!(d.requirements.iter().all(|r| r.file == 1));
}

#[cfg(unix)]
#[test]
fn a_storage_failure_still_fails_the_build() {
    use std::os::unix::fs::PermissionsExt;
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "package.json", "{broken");
    std::fs::set_permissions(dest.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    );
    std::fs::set_permissions(dest.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
}

#[test]
fn disabled_dependencies_record_no_files() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "package.json", "{broken");
    let mut o = options(dest.path());
    o.dependencies = false;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Disabled);
    assert!(
        !out.artifacts
            .iter()
            .any(|(r, _)| r.kind() == corfedo_model::ArtifactKind::Dependencies)
    );
}

#[test]
fn github_workflows_are_recognized_only_at_the_repository_root() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let workflow = "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v4\n";
    write(src.path(), ".github/workflows/ci.yml", workflow);
    write(src.path(), ".github/workflows/nested/x.yml", workflow);
    write(src.path(), "sub/.github/workflows/x.yml", workflow);
    write(
        src.path(),
        ".github/actions/setup/action.yml",
        "runs:\n  using: composite\n  steps:\n    - uses: ${{ inputs.a }}\n",
    );
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let d = deps(&out);
    assert_eq!(
        outcomes(&d),
        [
            (
                ".github/actions/setup/action.yml",
                FileOutcome::UnsupportedFormat,
                Some("uses-form")
            ),
            (".github/workflows/ci.yml", FileOutcome::Parsed, None),
        ]
    );
    assert_eq!(d.requirements.len(), 1);
    assert_eq!(
        d.requirements[0].namespace.as_deref(),
        Some("actions/checkout")
    );
}

#[test]
fn uv_lock_is_parsed_and_stored_without_search() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "src/app.py", "def served():\n    pass\n");
    write(
        src.path(),
        "uv.lock",
        "version = 1\nrevision = 3\nrequires-python = \">=3.11\"\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\nsource = { editable = \".\" }\ndependencies = [{ name = \"six\" }]\n\n[[package]]\nname = \"six\"\nversion = \"1.16.0\"\nsource = { registry = \"https://pypi.org/simple\" }\n",
    );
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(stored(&out), ["uv.lock"]);
    let d = deps(&out);
    assert_eq!(outcomes(&d), [("uv.lock", FileOutcome::Parsed, None)]);
    assert_eq!(d.files[0].format, "uv-lock-v1");
    assert_eq!(d.packages.len(), 2);
    assert_eq!(d.requirements[0].resolved_to, Some(1));
    d.validate().unwrap();
}

#[test]
fn lockfile_workspace_rules_read_the_manifests_of_the_build() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    // The lockfiles sort before their manifests, which the build reads on demand.
    write(
        src.path(),
        "rs/Cargo.lock",
        "version = 4\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\ndependencies = [\"b\"]\n[[package]]\nname = \"b\"\nversion = \"0.2.0\"\ndependencies = [\"c\"]\n[[package]]\nname = \"c\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    );
    write(
        src.path(),
        "rs/Cargo.toml",
        "[workspace]\nmembers = [\"members/*\"]\n",
    );
    write(
        src.path(),
        "rs/members/a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
    );
    write(
        src.path(),
        "rs/vendor-b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.2.0\"\n",
    );
    write(
        src.path(),
        "js/package.json",
        r#"{"private":true,"workspaces":["web"],"dependencies":{"x":"^1.0.0"}}"#,
    );
    write(
        src.path(),
        "js/web/package.json",
        r#"{"name":"web","version":"1.0.0","devDependencies":{"y":"^2.0.0"}}"#,
    );
    write(
        src.path(),
        "js/yarn.lock",
        "# yarn lockfile v1\n\nx@^1.0.0:\n  version \"1.0.0\"\n\ny@^2.0.0:\n  version \"2.1.0\"\n\nz@^3.0.0:\n  version \"3.0.0\"\n",
    );
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let d = deps(&out);
    d.validate().unwrap();
    let directness = |path: &str| {
        let file = d.files.iter().position(|f| f.path == path).unwrap() as u32;
        d.packages
            .iter()
            .filter(|p| p.file == file)
            .map(|p| (p.name.as_str(), p.is_direct))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        directness("rs/Cargo.lock"),
        [("a", Some(false)), ("b", Some(true)), ("c", Some(false))]
    );
    assert_eq!(
        directness("js/yarn.lock"),
        [
            ("x", Some(true)),
            ("y", Some(true)),
            ("z", Some(false)),
            ("web", Some(false))
        ]
    );
    let yarn = d
        .files
        .iter()
        .position(|f| f.path == "js/yarn.lock")
        .unwrap() as u32;
    let roots: Vec<_> = d
        .requirements
        .iter()
        .filter(|r| r.file == yarn)
        .map(|r| (r.from.is_some(), r.name.as_str(), r.resolved_to.is_some()))
        .collect();
    assert_eq!(roots, [(false, "x", true), (true, "y", true)]);
}

#[test]
fn pulumi_consumers_keep_external_and_local_sources_without_publishers_or_resolution() {
    use corfedo_deps::{Ecosystem, ReferenceKind, SourceKind};

    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "Pulumi.yaml",
        "name: consumer\nruntime: nodejs\npackages:\n  networking:\n    source: https://user:secret@git.example/acme/networking.git/components/shared?token=hidden\n    version: v1.3.0\n",
    );
    write(
        src.path(),
        "components/PulumiPlugin.json",
        r#"{"runtime":"python","packages":{"shared":"../../outside-checkout"}}"#,
    );
    write(src.path(), "Pulumi.production.yaml", "{broken");
    write(
        src.path(),
        "package.json",
        r#"{"name":"consumer","dependencies":{"@pulumi/aws":"^6.0.0"}}"#,
    );
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let d = deps(&out);
    d.validate().unwrap();
    assert_eq!(
        outcomes(&d),
        [
            ("Pulumi.yaml", FileOutcome::Parsed, None),
            ("components/PulumiPlugin.json", FileOutcome::Parsed, None),
            ("package.json", FileOutcome::Parsed, None),
        ]
    );
    assert_eq!(d.requirements.len(), 3);
    let git = &d.requirements[0];
    assert_eq!(git.name, "networking");
    assert_eq!(git.source_kind, Some(SourceKind::Git));
    assert_eq!(
        git.source.as_deref(),
        Some("https://git.example/acme/networking.git/components/shared")
    );
    assert_eq!(git.constraint, "v1.3.0");
    assert_eq!(git.reference_kind, Some(ReferenceKind::Symbolic));
    assert_eq!(git.reference.as_deref(), Some("v1.3.0"));
    assert_eq!(d.requirements[1].source_kind, Some(SourceKind::Local));
    assert_eq!(
        d.requirements[1].source.as_deref(),
        Some("../../outside-checkout")
    );
    assert_eq!(d.requirements[2].ecosystem, Ecosystem::Npm);
    assert_eq!(d.requirements[2].name, "@pulumi/aws");
    assert!(
        d.requirements
            .iter()
            .all(|r| r.resolved_to.is_none() && r.resolution.is_none())
    );
    assert!(d.packages.is_empty());
    assert!(d.published.iter().all(|p| p.ecosystem != Ecosystem::Pulumi));
}

#[test]
fn unsupported_pulumi_specs_reduce_coverage_without_losing_other_files() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "Pulumi.yml",
        "packages:\n  shared: https://git.example/acme/shared@v1.0.0\n",
    );
    write(
        src.path(),
        "bad/Pulumi.json",
        r#"{"packages":{"shared":{"source":42}}}"#,
    );
    write(
        src.path(),
        "unsupported/PulumiPlugin.yaml",
        "runtime: python\npackages:\n  valid: https://git.example/acme/shared@v1.0.0\n  random:\n    source: terraform-provider\n    version: 1.4.0\n    parameters: [hashicorp/random, 3.7.1]\n",
    );
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let d = deps(&out);
    d.validate().unwrap();
    assert_eq!(
        outcomes(&d),
        [
            ("Pulumi.yml", FileOutcome::Parsed, None),
            ("bad/Pulumi.json", FileOutcome::Malformed, Some("structure")),
            (
                "unsupported/PulumiPlugin.yaml",
                FileOutcome::UnsupportedFormat,
                Some("package-form")
            ),
        ]
    );
    assert_eq!(d.requirements.len(), 1);
    assert_eq!(d.requirements[0].file, 0);
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Complete);
}
