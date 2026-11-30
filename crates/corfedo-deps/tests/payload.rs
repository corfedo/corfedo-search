use corfedo_deps::*;

fn file(path: &str, outcome: FileOutcome) -> DependencyFile {
    DependencyFile {
        path: path.into(),
        ecosystem: Ecosystem::Npm,
        kind: FileKind::Lockfile,
        format: "npm-lock-v3".into(),
        bytes: 1,
        outcome,
        code: None,
    }
}

fn package(name: &str) -> Package {
    Package {
        file: 0,
        ecosystem: Ecosystem::Npm,
        namespace: None,
        name: name.into(),
        version: "1.0.0".into(),
        location: Some(format!("node_modules/{name}")),
        directory: None,
        dep_kind: Some(DepKind::Runtime),
        is_direct: Some(true),
        source_kind: Some(SourceKind::Registry),
        source: None,
        reference_kind: Some(ReferenceKind::Version),
        reference: None,
        contexts: vec![0, 1],
    }
}

fn requirement(from: Option<u32>, resolved_to: Option<u32>) -> Requirement {
    Requirement {
        file: 0,
        from,
        ecosystem: Ecosystem::Npm,
        namespace: None,
        name: "a".into(),
        constraint: "^1.0.0".into(),
        dep_kind: Some(DepKind::Runtime),
        resolved_to,
        resolution: resolved_to.map(|_| Resolution::LockfilePath),
        source_kind: Some(SourceKind::Registry),
        source: None,
        reference_kind: Some(ReferenceKind::Range),
        reference: None,
        context: Some(0),
        strength: Some(Strength::Strict),
        version: None,
        supplied: None,
        condition: None,
        gap: None,
    }
}

fn evidence() -> FileEvidence {
    FileEvidence {
        packages: vec![package("a"), package("b")],
        requirements: vec![requirement(None, Some(0)), requirement(Some(0), Some(1))],
        hashes: vec![
            Hash::of_package(1, HashKind::NpmIntegrity, "sha512-AAAA".into()),
            Hash::of_requirement(1, HashKind::PythonDistribution, "sha256:abcd".into()),
        ],
        published: vec![],
        contexts: vec![
            context("net8.0", None),
            context("net9.0", None),
            context("net8.0/win-x64", Some(0)),
            context("net10.0", None),
        ],
    }
}

fn context(name: &str, refines: Option<u32>) -> Context {
    Context {
        file: 0,
        name: name.into(),
        refines,
    }
}

#[test]
fn files_rebase_their_package_indexes_and_the_payload_validates() {
    let mut d = Dependencies::default();
    d.push(
        file("a/package-lock.json", FileOutcome::Parsed),
        Some(evidence()),
    )
    .unwrap();
    d.push(file("b/package-lock.json", FileOutcome::Malformed), None)
        .unwrap();
    d.push(
        file("c/package-lock.json", FileOutcome::Parsed),
        Some(evidence()),
    )
    .unwrap();
    d.validate().unwrap();
    assert_eq!(
        d.packages.iter().map(|p| p.file).collect::<Vec<_>>(),
        [0, 0, 2, 2]
    );
    let last = &d.requirements[3];
    assert_eq!(
        (last.file, last.from, last.resolved_to),
        (2, Some(2), Some(3))
    );
    let hash = &d.hashes[3];
    assert_eq!(
        (hash.file, hash.requirement, hash.algorithm),
        (2, Some(3), Some(HashAlgorithm::Sha256))
    );
    assert_eq!((d.hashes[2].package, d.hashes[2].file), (Some(3), 2));
    assert_eq!((d.contexts[6].file, d.contexts[6].refines), (2, Some(4)));
    assert_eq!(d.packages[2].contexts, [4, 5]);
    assert_eq!(d.requirements[3].context, Some(4));
    let json = serde_json::to_value(&d).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["files"][1]["outcome"], "malformed");
    assert_eq!(json["requirements"][0]["resolution"], "lockfile_path");
    assert_eq!(json["packages"][0]["ecosystem"], "npm");
    assert_eq!(json["packages"][0]["reference_kind"], "version");
    assert_eq!(json["hashes"][0]["kind"], "npm-integrity");
    assert_eq!(json["hashes"][0]["algorithm"], "sha512");
    assert_eq!(json["contexts"][2]["refines"], 0);
    assert_eq!(json["packages"][0]["contexts"][1], 1);
}

#[test]
fn evidence_requires_a_parsed_file() {
    let mut d = Dependencies::default();
    assert!(
        d.push(file("a", FileOutcome::Oversized), Some(evidence()))
            .is_err()
    );
    assert!(d.push(file("a", FileOutcome::Parsed), None).is_err());
}

type Change = Box<dyn Fn(&mut Dependencies)>;

#[test]
fn invariant_violations_are_rejected() {
    let valid = || {
        let mut d = Dependencies::default();
        d.push(
            file("a/package-lock.json", FileOutcome::Parsed),
            Some(evidence()),
        )
        .unwrap();
        d.push(
            file("b/package-lock.json", FileOutcome::Parsed),
            Some(evidence()),
        )
        .unwrap();
        d
    };
    let cases: Vec<(&str, Change)> = vec![
        ("schema", Box::new(|d| d.schema_version = 2)),
        (
            "index out of range",
            Box::new(|d| d.requirements[0].resolved_to = Some(9)),
        ),
        (
            "another file's package",
            Box::new(|d| d.requirements[0].resolved_to = Some(2)),
        ),
        (
            "from another file",
            Box::new(|d| d.requirements[3].from = Some(0)),
        ),
        (
            "resolution without target",
            Box::new(|d| d.requirements[0].resolved_to = None),
        ),
        (
            "target without resolution",
            Box::new(|d| d.requirements[0].resolution = None),
        ),
        (
            "evidence of an unparsed file",
            Box::new(|d| d.files[1].outcome = FileOutcome::Excluded),
        ),
        (
            "package file out of range",
            Box::new(|d| d.packages[0].file = 7),
        ),
        ("empty name", Box::new(|d| d.packages[0].name.clear())),
        (
            "control character",
            Box::new(|d| d.requirements[0].constraint = "^1\0".into()),
        ),
        (
            "long version",
            Box::new(|d| d.packages[0].version = "1".repeat(257)),
        ),
        ("empty format", Box::new(|d| d.files[0].format.clear())),
        (
            "link outside the target's contexts",
            Box::new(|d| d.requirements[0].context = Some(3)),
        ),
        (
            "link outside the requiring package's contexts",
            Box::new(|d| {
                d.packages[1].contexts.push(3);
                d.requirements[1].context = Some(3);
            }),
        ),
        (
            "unsorted contexts",
            Box::new(|d| d.packages[0].contexts.reverse()),
        ),
        ("empty context", Box::new(|d| d.contexts[0].name.clear())),
        (
            "context index out of range",
            Box::new(|d| d.requirements[0].context = Some(99)),
        ),
        (
            "package context of another file",
            Box::new(|d| d.packages[0].contexts = vec![0, 5]),
        ),
        (
            "requirement context of another file",
            Box::new(|d| d.requirements[0].context = Some(4)),
        ),
        (
            "context name twice in a file",
            Box::new(|d| d.contexts[1].name = "net8.0".into()),
        ),
        (
            "context refines itself",
            Box::new(|d| d.contexts[2].refines = Some(2)),
        ),
        (
            "context refines a refining context",
            Box::new(|d| d.contexts[3].refines = Some(2)),
        ),
        (
            "context refines another file's context",
            Box::new(|d| d.contexts[2].refines = Some(4)),
        ),
        (
            "contexts out of file order",
            Box::new(|d| d.contexts.swap(3, 4)),
        ),
        (
            "supplied from no file",
            Box::new(|d| {
                d.requirements[0].supplied = Some(Supplied {
                    value: "1.0.0".into(),
                    path: String::new(),
                    property: None,
                })
            }),
        ),
        (
            "empty supplied value",
            Box::new(|d| {
                d.requirements[0].supplied = Some(Supplied {
                    value: String::new(),
                    path: "Directory.Packages.props".into(),
                    property: Some("Version".into()),
                })
            }),
        ),
        (
            "classified with a gap",
            Box::new(|d| d.requirements[0].gap = Some(Gap::of(GapKind::Empty))),
        ),
        (
            "unclassified without a gap",
            Box::new(|d| {
                d.requirements[0].reference_kind = None;
                d.requirements[0].strength = None;
            }),
        ),
        (
            "range without strength",
            Box::new(|d| d.requirements[0].strength = None),
        ),
        (
            "strength of a symbolic reference",
            Box::new(|d| d.requirements[0].reference_kind = Some(ReferenceKind::Symbolic)),
        ),
        (
            "one version without its version",
            Box::new(|d| d.requirements[0].reference_kind = Some(ReferenceKind::Version)),
        ),
        (
            "version of a strict range",
            Box::new(|d| d.requirements[0].version = Some("1.0.0".into())),
        ),
        (
            "empty condition",
            Box::new(|d| d.requirements[0].condition = Some(String::new())),
        ),
        (
            "source without its kind",
            Box::new(|d| {
                d.packages[0].source_kind = None;
                d.packages[0].source = Some("https://registry.example/".into());
            }),
        ),
        (
            "reference without a reference kind",
            Box::new(|d| d.requirements[0].reference = Some("main".into())),
        ),
        (
            "location with a registry source",
            Box::new(|d| d.packages[0].reference_kind = Some(ReferenceKind::Location)),
        ),
        (
            "abbreviated commit",
            Box::new(|d| {
                d.packages[0].reference_kind = Some(ReferenceKind::Commit);
                d.packages[0].reference = Some("4c59b707".into());
            }),
        ),
        (
            "digest without an algorithm",
            Box::new(|d| {
                d.packages[0].reference_kind = Some(ReferenceKind::Digest);
                d.packages[0].reference = Some("abcdef".into());
            }),
        ),
        (
            "long source",
            Box::new(|d| d.packages[0].source = Some("x".repeat(2049))),
        ),
        ("ownerless hash", Box::new(|d| d.hashes[0].package = None)),
        (
            "two hash owners",
            Box::new(|d| d.hashes[0].requirement = Some(0)),
        ),
        (
            "hash owned by another file's package",
            Box::new(|d| d.hashes[0].package = Some(3)),
        ),
        (
            "hash owned by another file's requirement",
            Box::new(|d| d.hashes[1].requirement = Some(2)),
        ),
        (
            "name owner outside a checksums file",
            Box::new(|d| {
                d.hashes[0].package = None;
                d.hashes[0].name = Some("a".into());
                d.hashes[0].version = Some("1.0.0".into());
            }),
        ),
        (
            "name without version",
            Box::new(|d| {
                d.files[0].kind = FileKind::Checksums;
                d.packages.clear();
                d.requirements.clear();
                d.hashes.clear();
                d.hashes.push(Hash::of_version(
                    "a".into(),
                    "1".into(),
                    HashKind::GoModuleH1,
                    "h1:x".into(),
                ));
                d.hashes[0].version = None;
            }),
        ),
        (
            "package in a checksums file",
            Box::new(|d| d.files[0].kind = FileKind::Checksums),
        ),
        ("empty hash", Box::new(|d| d.hashes[0].value.clear())),
        (
            "long hash",
            Box::new(|d| d.hashes[0].value = "a".repeat(257)),
        ),
    ];
    valid().validate().unwrap();
    for (name, change) in cases {
        let mut d = valid();
        change(&mut d);
        assert!(d.validate().is_err(), "{name}");
    }
}

#[test]
fn unstorable_values_make_a_file_malformed() {
    let content = format!(r#"{{"dependencies":{{"a":"{}"}}}}"#, "1".repeat(1025));
    let failure = DepRegistry::new()
        .extract_file("package.json", &content, &corfedo_deps::Isolated)
        .unwrap()
        .result
        .unwrap_err();
    assert_eq!(
        (failure.outcome, failure.code),
        (FileOutcome::Malformed, Some("invalid-value"))
    );
    let nul = DepRegistry::new()
        .extract_file(
            "package.json",
            r#"{"dependencies":{"a":"\u0000"}}"#,
            &corfedo_deps::Isolated,
        )
        .unwrap();
    assert_eq!(nul.result.unwrap_err().code, Some("invalid-value"));
}

#[test]
fn checksums_files_hold_hashes_owned_by_name_and_version() {
    let mut d = Dependencies::default();
    let mut checksums = file("go.sum", FileOutcome::Parsed);
    checksums.kind = FileKind::Checksums;
    let evidence = FileEvidence {
        hashes: vec![Hash::of_version(
            "github.com/x/lib".into(),
            "v1.2.0".into(),
            HashKind::GoModuleH1,
            "h1:abc=".into(),
        )],
        ..FileEvidence::default()
    };
    d.push(checksums, Some(evidence)).unwrap();
    d.validate().unwrap();
    assert_eq!(
        serde_json::to_value(&d).unwrap()["files"][0]["kind"],
        "checksums"
    );
}

#[test]
fn minimum_ranges_name_their_version_and_conditions_are_written_text() {
    let mut e = evidence();
    e.requirements[0].strength = Some(Strength::Minimum);
    e.requirements[0].version = Some("1.0.0".into());
    e.requirements[0].condition = Some("'$(TargetFramework)' == 'net472'".into());
    let mut d = Dependencies::default();
    d.push(file("package-lock.json", FileOutcome::Parsed), Some(e))
        .unwrap();
    d.validate().unwrap();
    let json = serde_json::to_value(&d).unwrap();
    assert_eq!(json["requirements"][0]["strength"], "minimum");
    assert_eq!(
        json["requirements"][0]["condition"],
        "'$(TargetFramework)' == 'net472'"
    );
}

#[test]
fn accounted_bytes_include_hashes() {
    let mut e = evidence();
    let base = e.accounted_bytes();
    e.hashes.push(Hash::of_package(
        0,
        HashKind::NpmIntegrity,
        "sha1-x".repeat(20),
    ));
    assert!(e.accounted_bytes() > base + 120);
}
