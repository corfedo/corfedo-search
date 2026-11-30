use corfedo_deps::*;
#[test]
fn every_parser_dispatches_deeper_manifest_evidence() {
    let cases = [
        (
            "package.json",
            r#"{"name":"app","peerDependencies":{"@scope/lib":"^1"},"optionalDependencies":{"other":"2"}}"#,
        ),
        (
            "Cargo.toml",
            "[package]\nname='app'\nversion='1'\n[target.'cfg(unix)'.dependencies]\nrenamed={package='actual',version='2'}",
        ),
        (
            "pyproject.toml",
            "[project]\nname='app'\ndependencies=['requests[socks]>=2; python_version>\"3\"']",
        ),
        (
            "go.mod",
            "module example/app\nrequire example/old v1.0.0\nreplace example/old => example/new v2.0.0\n",
        ),
        (
            "pom.xml",
            "<project><groupId>org.app</groupId><artifactId>app</artifactId><dependencies><dependency><groupId>org.lib</groupId><artifactId>core</artifactId><version>1</version><scope>test</scope></dependency></dependencies></project>",
        ),
        (
            "build.gradle.kts",
            "dependencies { implementation(\"org.lib:core:1\") }",
        ),
        (
            "app.csproj",
            "<Project><ItemGroup><PackageReference Include=\"Core\"><Version>2</Version></PackageReference></ItemGroup></Project>",
        ),
        ("Gemfile", "group :development do\n gem 'rack', '~> 3'\nend"),
        (
            "composer.json",
            r#"{"name":"org/app","require-dev":{"org/lib":"^1"}}"#,
        ),
        (
            "Package.swift",
            "let package = Package(name: \"App\", dependencies: [.package(url: \"https://example.org/core.git\", from: \"1.0.0\")])",
        ),
        (
            "pubspec.yaml",
            "name: app\ndev_dependencies:\n  core: ^1.0.0\n",
        ),
        (
            "build.sbt",
            "scalaVersion := \"2.13.14\"\nlibraryDependencies += \"org.lib\" %% \"core\" % \"1\"",
        ),
        (
            "mix.exs",
            "defp deps do\n [{:core, \"~> 1\", only: :test}]\nend",
        ),
        (
            "app.cabal",
            "name: app\nlibrary\n  build-depends: base >= 4, text >= 1\n",
        ),
        (
            "conanfile.txt",
            "[requires]\ncore/1.0\n[build_requires]\ntool/2.0\n",
        ),
        (
            "Dockerfile",
            "FROM registry.example:5000/org/image AS build\nFROM build AS runtime\n",
        ),
        (
            "main.tf",
            "module \"net\" {\n  source  = \"terraform-aws-modules/vpc/aws\"\n  version = \"1\"\n}\n",
        ),
        (
            ".github/workflows/ci.yml",
            "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v4\n",
        ),
        (
            "Pulumi.yaml",
            "packages:\n  shared: https://git.example/acme/components.git/shared@v1.0.0\n",
        ),
    ];
    let registry = DepRegistry::new();
    assert_eq!(corfedo_deps::ecosystems::all_parsers().len(), cases.len());
    for (path, content) in cases {
        let out = registry
            .extract_file(path, content, &corfedo_deps::Isolated)
            .unwrap();
        assert_eq!(out.kind, FileKind::Manifest, "{path}");
        let evidence = out.result.unwrap_or_else(|e| panic!("{path}: {e:?}"));
        assert!(!evidence.requirements.is_empty(), "{path}");
        assert!(evidence.packages.is_empty(), "{path}");
        for r in &evidence.requirements {
            assert!(!r.name.is_empty());
            assert_eq!((r.from, r.resolved_to, r.resolution), (None, None, None));
        }
    }
}

#[test]
fn container_ports_and_stage_aliases_are_not_packages() {
    let out = DepRegistry::new()
        .extract_file(
            "Dockerfile",
            "FROM registry.example:5000/org/image AS build\nFROM build AS runtime\n",
            &corfedo_deps::Isolated,
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(out.requirements.len(), 1);
    assert_eq!(out.requirements[0].name, "registry.example:5000/org/image");
    assert_eq!(out.requirements[0].constraint, "");
}

#[test]
fn renamed_cargo_dependencies_and_lock_versions_are_canonical() {
    let r = DepRegistry::new();
    let m = r
        .extract_file(
            "Cargo.toml",
            "[dependencies]\nalias={package='actual',version='1'}\n",
            &corfedo_deps::Isolated,
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(m.requirements[0].name, "actual");
    let lock=r.extract_file("Cargo.lock","version=4\n[[package]]\nname='app'\nversion='1'\ndependencies=['actual']\n[[package]]\nname='actual'\nversion='1.2.3'\n", &corfedo_deps::Isolated).unwrap().result.unwrap();
    let e = &lock.requirements[0];
    assert_eq!(
        (e.from, e.resolution, e.reference_kind),
        (Some(0), Some(Resolution::LockfileName), None)
    );
    assert_eq!(
        lock.packages[e.resolved_to.unwrap() as usize].version,
        "1.2.3"
    );
}

#[test]
fn unsupported_versions_and_invalid_structured_inputs_have_outcomes() {
    let r = DepRegistry::new();
    for path in [
        "package-lock.json",
        "Package.resolved",
        "packages.lock.json",
    ] {
        let failure = r
            .extract_file(
                path,
                r#"{"version":99,"lockfileVersion":99}"#,
                &corfedo_deps::Isolated,
            )
            .unwrap()
            .result
            .unwrap_err();
        assert_eq!(
            (failure.outcome, failure.code),
            (FileOutcome::UnsupportedFormat, Some("lockfile-version")),
            "{path}"
        );
    }
    let failure = r
        .extract_file("Cargo.lock", "version=99", &corfedo_deps::Isolated)
        .unwrap()
        .result
        .unwrap_err();
    assert_eq!(failure.outcome, FileOutcome::UnsupportedFormat);
    for (path, content) in [
        ("package.json", "{broken"),
        ("Cargo.toml", "[broken"),
        ("composer.lock", "{broken"),
        ("pubspec.yaml", "name: [broken"),
        ("app.csproj", "<Project><broken>"),
        ("pom.xml", "<project><broken>"),
    ] {
        let failure = r
            .extract_file(path, content, &corfedo_deps::Isolated)
            .unwrap()
            .result
            .unwrap_err();
        assert_eq!(
            (failure.outcome, failure.code),
            (FileOutcome::Malformed, Some("syntax")),
            "{path}"
        );
    }
}

#[test]
fn supported_empty_and_static_approximation_are_explicit() {
    let r = DepRegistry::new();
    let empty = r
        .extract_file("package.json", "{}", &corfedo_deps::Isolated)
        .unwrap();
    assert_eq!(empty.result.unwrap(), FileEvidence::default());
    let static_result = r
        .extract_file(
            "build.gradle",
            "dependencies { implementation('org:lib:1') }",
            &corfedo_deps::Isolated,
        )
        .unwrap();
    assert!(static_result.result.is_ok());
    assert!(!static_result.diagnostics.is_empty());
    assert!(!r.recognizes("readme.txt"));
    assert!(
        r.extract_file("readme.txt", "", &corfedo_deps::Isolated)
            .is_none()
    );
}

#[test]
fn lock_constraints_preserve_uncertainty_and_directness() {
    let r = DepRegistry::new();
    let result=r.extract_file("package-lock.json",r#"{"lockfileVersion":3,"packages":{"":{"dependencies":{"react":"^18"}},"node_modules/react":{"version":"18.2.0","dependencies":{"other":"^1"}},"node_modules/other":{"version":"2.0.0"}}}"#, &corfedo_deps::Isolated).unwrap().result.unwrap();
    let react = result.packages.iter().find(|p| p.name == "react").unwrap();
    assert_eq!(react.is_direct, Some(true));
    let other = result.packages.iter().find(|p| p.name == "other").unwrap();
    assert_eq!(other.is_direct, Some(false));
    // The constraint text is kept; the lockfile's own path rule decides the installed package.
    let requirement = result
        .requirements
        .iter()
        .find(|r| r.name == "other")
        .unwrap();
    assert_eq!(
        (requirement.constraint.as_str(), requirement.reference_kind),
        ("^1", Some(ReferenceKind::Range))
    );
    assert_eq!(
        result.packages[requirement.resolved_to.unwrap() as usize].version,
        "2.0.0"
    );
}

#[test]
fn unresolved_image_arguments_are_gaps_and_invalid_json_shapes_fail() {
    let r = DepRegistry::new();
    let unresolved = r
        .extract_file(
            "Dockerfile",
            "FROM image:${UNKNOWN}\n",
            &corfedo_deps::Isolated,
        )
        .unwrap()
        .result
        .unwrap();
    let [requirement] = unresolved.requirements.as_slice() else {
        panic!("one requirement");
    };
    assert_eq!(
        (requirement.name.as_str(), requirement.constraint.as_str()),
        ("image", "${UNKNOWN}")
    );
    assert_eq!(
        requirement.gap,
        Some(corfedo_deps::Gap::about(
            corfedo_deps::GapKind::UnresolvedProperty,
            "UNKNOWN"
        ))
    );
    for path in ["package.json", "composer.json", "vcpkg.json"] {
        let failure = r
            .extract_file(path, "[]", &corfedo_deps::Isolated)
            .unwrap()
            .result
            .unwrap_err();
        assert_eq!(
            (failure.outcome, failure.code),
            (FileOutcome::Malformed, Some("structure"))
        );
    }
}

#[test]
fn parser_resource_limits_fail_instead_of_returning_partial_evidence() {
    let registry = DepRegistry::new();
    let limit = |path: &str, content: &str| {
        let failure = registry
            .extract_file(path, content, &corfedo_deps::Isolated)
            .unwrap()
            .result
            .unwrap_err();
        assert_eq!(
            (failure.outcome, failure.code),
            (FileOutcome::Malformed, Some("limit")),
            "{path}"
        );
    };
    for path in ["Gemfile.lock", "mix.lock"] {
        limit(path, &"\n".repeat(100_001));
    }
    let cabal = format!(
        "library\n build-depends: base\n{}",
        "  , text\n".repeat(10_001)
    );
    limit("app.cabal", &cabal);
}

#[test]
fn setup_py_publishes_static_names_without_requirements() {
    let r = DepRegistry::new();
    let extraction = r
        .extract_file(
            "pkg/setup.py",
            "from setuptools import setup\nif cuda:\n    name = f'lib-cuda-{v}'\nelse:\n    name = 'lib-cpu'\nsetup(name=name, install_requires=['numpy'])\n",
            &corfedo_deps::Isolated,
        )
        .unwrap();
    assert_eq!(
        (extraction.kind, extraction.format.as_str()),
        (corfedo_deps::payload::FileKind::Manifest, "setup-py")
    );
    assert_eq!(
        extraction.diagnostics,
        [
            corfedo_deps::STATIC_DEPENDENCY_EVIDENCE,
            corfedo_deps::UNRESOLVED_PUBLISHED_NAME
        ]
    );
    let evidence = extraction.result.unwrap();
    assert!(evidence.requirements.is_empty());
    assert_eq!(
        evidence
            .published
            .iter()
            .map(|p| (p.name.as_str(), p.source))
            .collect::<Vec<_>>(),
        [(
            "lib-cpu",
            corfedo_deps::types::PackageSource::SetupConditional
        )]
    );
}
