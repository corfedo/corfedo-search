use super::*;

#[test]
fn test_pyproject_toml_pep621() {
    let content = r#"
[project]
name = "my-app"
dependencies = [
    "requests>=2.28",
    "flask",
    "numpy==1.24.0",
]

[project.optional-dependencies]
dev = ["pytest>=7.0"]
"#;
    let parser = PythonParser;
    let edges = parser.parse_manifest("pyproject.toml", content).unwrap();
    assert_eq!(edges.len(), 4);

    let requests = edges.iter().find(|e| e.to.name == "requests").unwrap();
    assert_eq!(requests.to.version, ">=2.28");
    assert_eq!(requests.dep_kind, DepKind::Runtime);
    assert_eq!(requests.from.name, "my-app");

    let flask = edges.iter().find(|e| e.to.name == "flask").unwrap();
    assert_eq!(flask.to.version, "");

    let numpy = edges.iter().find(|e| e.to.name == "numpy").unwrap();
    assert_eq!(numpy.to.version, "==1.24.0");

    let pytest = edges.iter().find(|e| e.to.name == "pytest").unwrap();
    assert_eq!(pytest.dep_kind, DepKind::Optional);
}

#[test]
fn test_pyproject_keeps_whole_specifier_and_marker() {
    let content = r#"
[project]
name = "app"
dependencies = [
    "requests[socks] >=2.28,<3 ; python_version < '3.8'",
    "numpy==1.24.0",
    "attrs (==23.1.0)",
    "urllib3==1.*",
    "tool @ git+https://github.com/o/tool@v1.0 ; sys_platform == 'linux'",
]
[project.optional-dependencies]
dev = ["pytest>=7.0; extra == 'dev'"]
[tool.poetry.dependencies]
celery = "^5.3"
"#;
    let evidence = PythonParser
        .parse_manifest_in("pyproject.toml", content, &crate::Isolated)
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.constraint.as_str(),
                r.reference_kind,
                r.condition.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                "requests",
                ">=2.28,<3",
                Some(ReferenceKind::Range),
                Some("python_version < '3.8'")
            ),
            ("numpy", "==1.24.0", Some(ReferenceKind::Version), None),
            ("attrs", "==23.1.0", Some(ReferenceKind::Version), None),
            ("urllib3", "==1.*", Some(ReferenceKind::Range), None),
            (
                "tool",
                "",
                Some(ReferenceKind::Symbolic),
                Some("sys_platform == 'linux'")
            ),
            (
                "pytest",
                ">=7.0",
                Some(ReferenceKind::Range),
                Some("extra == 'dev'")
            ),
            // Poetry's grammar is not PEP 440: kept as written, not classified.
            ("celery", "^5.3", None, None),
        ]
    );
}

#[test]
fn test_requirements_marker_is_condition() {
    let content = "flask==2.3.0 ; python_version < \"3.8\"\nrequests>=2.28\n";
    let evidence = PythonParser
        .parse_manifest_in("requirements.txt", content, &crate::Isolated)
        .unwrap();
    let conditions: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| (r.constraint.as_str(), r.condition.as_deref()))
        .collect();
    assert_eq!(
        conditions,
        vec![
            ("==2.3.0", Some("python_version < \"3.8\"")),
            (">=2.28", None)
        ]
    );
}

#[test]
fn test_pyproject_toml_poetry() {
    let content = r#"
[tool.poetry]
name = "my-poetry-app"

[tool.poetry.dependencies]
python = "^3.11"
requests = "^2.28"
celery = {version = "^5.3", optional = true}

[tool.poetry.dev-dependencies]
pytest = "^7.0"
"#;
    let parser = PythonParser;
    let edges = parser.parse_manifest("pyproject.toml", content).unwrap();
    // python is skipped, so: requests + celery (Runtime) + pytest (Dev)
    assert_eq!(edges.len(), 3);

    let requests = edges.iter().find(|e| e.to.name == "requests").unwrap();
    assert_eq!(requests.to.version, "^2.28");
    assert_eq!(requests.dep_kind, DepKind::Runtime);

    let pytest = edges.iter().find(|e| e.to.name == "pytest").unwrap();
    assert_eq!(pytest.dep_kind, DepKind::Dev);
}

#[test]
fn test_requirements_txt() {
    let content = r#"# This is a comment
flask==2.3.0
requests>=2.28.0,<3
numpy~=1.24
boto3
-r other-requirements.txt
--index-url https://pypi.org/simple
"#;
    let parser = PythonParser;
    let edges = parser.parse_manifest("requirements.txt", content).unwrap();
    assert_eq!(edges.len(), 4);

    let flask = edges.iter().find(|e| e.to.name == "flask").unwrap();
    assert_eq!(flask.to.version, "==2.3.0");
    assert_eq!(
        flask.provenance.reference_kind,
        Some(ReferenceKind::Version)
    );

    let requests = edges.iter().find(|e| e.to.name == "requests").unwrap();
    assert_eq!(requests.to.version, ">=2.28.0,<3");
    assert_eq!(
        requests.provenance.reference_kind,
        Some(ReferenceKind::Range)
    );

    let boto3 = edges.iter().find(|e| e.to.name == "boto3").unwrap();
    assert_eq!(boto3.to.version, "");
}

#[test]
fn test_pipfile() {
    let content = r#"
[packages]
requests = "*"
flask = ">=2.0"

[dev-packages]
pytest = ">=7.0"
"#;
    let parser = PythonParser;
    let edges = parser.parse_manifest("Pipfile", content).unwrap();
    assert_eq!(edges.len(), 3);

    let requests = edges.iter().find(|e| e.to.name == "requests").unwrap();
    assert_eq!(requests.to.version, "");
    assert_eq!(requests.dep_kind, DepKind::Runtime);

    let pytest = edges.iter().find(|e| e.to.name == "pytest").unwrap();
    assert_eq!(pytest.dep_kind, DepKind::Dev);
}

#[test]
fn pipfile_key_extras_are_not_part_of_the_name() {
    let content = r#"
[packages]
"mkdocs-material[imaging]" = "*"
"uvicorn[standard]" = {version = ">=0.30", extras = ["standard"]}
"#;
    let edges = PythonParser.parse_manifest("Pipfile", content).unwrap();
    let names: Vec<_> = edges.iter().map(|e| e.to.name.as_str()).collect();
    assert_eq!(names, ["mkdocs-material", "uvicorn"]);
    assert_eq!(edges[1].to.version, ">=0.30");
}

#[test]
fn test_poetry_lock() {
    let content = r#"
[metadata]
lock-version = "2.0"

[[package]]
name = "requests"
version = "2.31.0"

[package.dependencies]
certifi = ">=2017.4.17"
urllib3 = ">=1.21.1,<3"

[[package]]
name = "certifi"
version = "2023.11.17"
"#;
    let parser = PythonParser;
    let edges = parser.parse_lock("poetry.lock", content).unwrap().unwrap();

    // requests root edge + requests->certifi + requests->urllib3 + certifi root edge
    assert_eq!(edges.len(), 4);

    let requests_root = edges
        .iter()
        .find(|e| e.to.name == "requests" && e.from.name.is_empty())
        .unwrap();
    assert_eq!(requests_root.to.version, "2.31.0");
    assert_eq!(requests_root.resolution_kind, ResolutionKind::Pinned);

    let certifi_dep = edges
        .iter()
        .find(|e| e.from.name == "requests" && e.to.name == "certifi")
        .unwrap();
    assert_eq!(certifi_dep.to.version, ">=2017.4.17");
}

#[test]
fn test_poetry_lock_unsupported_version() {
    let content = r#"
[metadata]
lock-version = "1.0"

[[package]]
name = "foo"
version = "1.0.0"
"#;
    let parser = PythonParser;
    let result = parser.parse_lock("poetry.lock", content);
    assert!(matches!(
        result,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
}

#[test]
fn test_pipfile_lock() {
    let json = r#"{
  "_meta": {"pipfile-spec": 6},
  "default": {
    "requests": {"version": "==2.31.0"},
    "flask": {"version": "==2.3.0"}
  },
  "develop": {
    "pytest": {"version": "==7.4.0"}
  }
}"#;
    let parser = PythonParser;
    let edges = parser.parse_lock("Pipfile.lock", json).unwrap().unwrap();
    assert_eq!(edges.len(), 3);

    let requests = edges.iter().find(|e| e.to.name == "requests").unwrap();
    assert_eq!(requests.to.version, "2.31.0"); // == stripped
    assert_eq!(requests.dep_kind, DepKind::Runtime);

    let pytest = edges.iter().find(|e| e.to.name == "pytest").unwrap();
    assert_eq!(pytest.dep_kind, DepKind::Dev);
    assert_eq!(pytest.to.version, "7.4.0");
}

#[test]
fn test_published_packages_pep621() {
    let content = "[project]\nname = \"my-lib\"\n";
    let parser = PythonParser;
    let pkgs = parser.published_packages("pyproject.toml", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my-lib");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Pypi);
}

#[test]
fn test_published_packages_poetry() {
    let content = "[tool.poetry]\nname = \"my-poetry-lib\"\n";
    let parser = PythonParser;
    let pkgs = parser.published_packages("pyproject.toml", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my-poetry-lib");
}

#[test]
fn test_invalid_toml() {
    let parser = PythonParser;
    let result = parser.parse_manifest("pyproject.toml", "not valid {{{{");
    assert!(result.is_err());
}

fn uv(content: &str) -> Result<FileEvidence, crate::Failure> {
    let x = crate::DepRegistry::new()
        .extract_file("uv.lock", content, &crate::Isolated)
        .unwrap();
    assert_eq!(x.ecosystem, Ecosystem::Pypi);
    assert_eq!(x.kind, crate::FileKind::Lockfile);
    if x.result.is_ok() {
        assert_eq!(x.format, "uv-lock-v1");
    }
    x.result
}

fn uv_failure(content: &str) -> (crate::FileOutcome, Option<&'static str>) {
    let failure = uv(content).unwrap_err();
    (failure.outcome, failure.code)
}

fn package<'a>(e: &'a FileEvidence, name: &str) -> (u32, &'a Package) {
    let (i, p) = e
        .packages
        .iter()
        .enumerate()
        .find(|(_, p)| p.name == name)
        .unwrap();
    (i as u32, p)
}

const PYPI: &str = r#"source = { registry = "https://pypi.org/simple" }"#;

#[test]
fn uv_single_project_lock_resolves_from_its_implicit_root() {
    let content = format!(
        r#"
version = 1
requires-python = ">=3.11"

[[package]]
name = "app"
version = "0.1.0"
source = {{ editable = "." }}
dependencies = [{{ name = "requests" }}]

[[package]]
name = "certifi"
version = "2024.8.30"
{PYPI}

[[package]]
name = "requests"
version = "2.32.3"
{PYPI}
dependencies = [{{ name = "certifi" }}]
sdist = {{ url = "https://files.example/requests-2.32.3.tar.gz", hash = "sha256:aa", size = 1 }}
wheels = [{{ url = "https://files.example/requests-2.32.3-py3-none-any.whl", hash = "sha256:bb", size = 2 }}]
"#
    );
    let e = uv(&content).unwrap();
    let (app, root) = package(&e, "app");
    assert_eq!(
        (
            root.source_kind,
            root.source.as_deref(),
            root.reference_kind
        ),
        (
            Some(SourceKind::Local),
            Some("."),
            Some(ReferenceKind::Location)
        )
    );
    let (requests, r) = package(&e, "requests");
    let (certifi, c) = package(&e, "certifi");
    assert_eq!(
        (r.source_kind, r.source.as_deref(), r.reference_kind),
        (
            Some(SourceKind::Registry),
            Some("https://pypi.org/simple"),
            Some(ReferenceKind::Version)
        )
    );
    assert_eq!(
        (root.is_direct, r.is_direct, c.is_direct),
        (Some(false), Some(true), Some(false))
    );
    assert!(e.packages.iter().all(|p| p.dep_kind.is_none()));
    let edges: Vec<_> = e
        .requirements
        .iter()
        .map(|q| (q.from, q.name.as_str(), q.resolved_to, q.resolution))
        .collect();
    assert_eq!(
        edges,
        [
            (
                Some(app),
                "requests",
                Some(requests),
                Some(Resolution::LockfileName)
            ),
            (
                Some(requests),
                "certifi",
                Some(certifi),
                Some(Resolution::LockfileName)
            ),
        ]
    );
    let q = &e.requirements[0];
    assert_eq!(
        (
            q.constraint.as_str(),
            q.dep_kind,
            q.reference_kind,
            q.source_kind
        ),
        ("", Some(DepKind::Runtime), None, None)
    );
    let hashes: Vec<_> = e
        .hashes
        .iter()
        .map(|h| (h.package, h.kind, h.algorithm, h.value.as_str()))
        .collect();
    assert_eq!(
        hashes,
        [
            (
                Some(requests),
                HashKind::PythonDistribution,
                Some(crate::HashAlgorithm::Sha256),
                "sha256:aa"
            ),
            (
                Some(requests),
                HashKind::PythonDistribution,
                Some(crate::HashAlgorithm::Sha256),
                "sha256:bb"
            ),
        ]
    );
    assert!(e.published.is_empty());
}

#[test]
fn uv_workspace_members_extras_and_groups() {
    let content = format!(
        r#"
version = 1
revision = 5
requires-python = ">=3.11"

[manifest]
members = ["lib", "root"]

[[package]]
name = "click"
version = "8.1.7"
{PYPI}

[[package]]
name = "iniconfig"
version = "2.0.0"
{PYPI}

[[package]]
name = "lib"
version = "1.0.0"
source = {{ editable = "packages/lib" }}

[package.dependency-groups]
test = [{{ name = "pluggy" }}]

[[package]]
name = "pluggy"
version = "1.5.0"
{PYPI}

[[package]]
name = "pytest"
version = "8.3.3"
{PYPI}
dependencies = [{{ name = "iniconfig" }}, {{ name = "pluggy" }}]

[[package]]
name = "root"
version = "0.1.0"
source = {{ virtual = "." }}
dependencies = [{{ name = "lib", source = {{ editable = "packages/lib" }} }}]

[package.optional-dependencies]
cli = [{{ name = "click", marker = "sys_platform != 'win32'" }}]

[package.dev-dependencies]
dev = [{{ name = "pytest" }}]
lint = []
"#
    );
    let e = uv(&content).unwrap();
    let direct: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.is_direct))
        .collect();
    assert_eq!(
        direct,
        [
            ("click", Some(true)),
            ("iniconfig", Some(false)),
            ("lib", Some(true)),
            ("pluggy", Some(true)),
            ("pytest", Some(true)),
            ("root", Some(false)),
        ]
    );
    let kinds: Vec<_> = e
        .requirements
        .iter()
        .map(|q| {
            (
                e.packages[q.from.unwrap() as usize].name.as_str(),
                q.name.as_str(),
                q.dep_kind,
                e.packages[q.resolved_to.unwrap() as usize].name.as_str(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("lib", "pluggy", Some(DepKind::Dev), "pluggy"),
            ("pytest", "iniconfig", Some(DepKind::Runtime), "iniconfig"),
            ("pytest", "pluggy", Some(DepKind::Runtime), "pluggy"),
            ("root", "lib", Some(DepKind::Runtime), "lib"),
            ("root", "click", Some(DepKind::Optional), "click"),
            ("root", "pytest", Some(DepKind::Dev), "pytest"),
        ]
    );
}

#[test]
fn uv_two_versions_of_one_name_resolve_by_version_and_source() {
    let content = format!(
        r#"
version = 1
revision = 3
requires-python = ">=3.11"
resolution-markers = ["python_full_version >= '3.13'", "python_full_version < '3.13'"]

[[package]]
name = "app"
version = "0.1.0"
source = {{ editable = "." }}
dependencies = [
    {{ name = "scipy", version = "1.17.1", source = {{ registry = "https://pypi.org/simple" }}, marker = "python_full_version < '3.13'" }},
    {{ name = "scipy", version = "1.18.1", source = {{ registry = "https://pypi.org/simple" }}, marker = "python_full_version >= '3.13'" }},
]

[[package]]
name = "scipy"
version = "1.17.1"
{PYPI}
resolution-markers = ["python_full_version < '3.13'"]

[[package]]
name = "scipy"
version = "1.18.1"
{PYPI}
resolution-markers = ["python_full_version >= '3.13'"]
"#
    );
    let e = uv(&content).unwrap();
    let targets: Vec<_> = e
        .requirements
        .iter()
        .map(|q| {
            let p = &e.packages[q.resolved_to.unwrap() as usize];
            (
                q.constraint.as_str(),
                q.reference_kind,
                p.version.as_str(),
                p.is_direct,
            )
        })
        .collect();
    assert_eq!(
        targets,
        [
            ("1.17.1", Some(ReferenceKind::Version), "1.17.1", Some(true)),
            ("1.18.1", Some(ReferenceKind::Version), "1.18.1", Some(true)),
        ]
    );

    // uv completes a missing source only for a name with one package, so a stated version alone does not name one
    // of two packages; a missing version names only a source tree.
    for entry in [
        r#"{ name = "scipy", version = "1.17.1" }"#,
        r#"{ name = "scipy", source = { registry = "https://pypi.org/simple" } }"#,
        r#"{ name = "scipy" }"#,
        r#"{ name = "scipy", version = "1.19.0", source = { registry = "https://pypi.org/simple" } }"#,
        r#"{ name = "absent" }"#,
    ] {
        let start = content.find("dependencies = [").unwrap();
        let end = start + content[start..].find("\n]\n").unwrap() + 3;
        let broken = format!(
            "{}dependencies = [{entry}]\n{}",
            &content[..start],
            &content[end..]
        );
        assert_eq!(
            uv_failure(&broken),
            (crate::FileOutcome::Malformed, Some("structure")),
            "{entry}"
        );
    }
}

#[test]
fn uv_every_source_kind_and_its_hashes() {
    let commit = "0dacfd662c64cb4ceb16e6cf65a157a8b715b979";
    let content = format!(
        r#"
version = 1
revision = 2
requires-python = ">=3.11"

[[package]]
name = "a-registry"
version = "1.0.0"
source = {{ registry = "../local-index" }}
sdist = {{ path = "a_registry-1.0.0.tar.gz", hash = "md5:00112233445566778899aabbccddeeff" }}
wheels = [
    {{ path = "a_registry-1.0.0-py3-none-any.whl", hash = "blake2b:aa" }},
    {{ url = "https://files.example/a_registry-1.0.0-py3-none-any.whl", hash = "sha512:bb" }},
]

[[package]]
name = "b-git"
version = "0.1.0"
source = {{ git = "https://user:token@github.com/org/b.git?tag=v0.1.0#{commit}" }}

[[package]]
name = "c-git-archive"
version = "0.2.0"
source = {{ git = "https://github.com/org/c?path=dist%2Fc-0.2.0.tar.gz#{commit}" }}
sdist = {{ hash = "sha256:cc" }}

[[package]]
name = "d-url"
version = "1.0.0"
source = {{ url = "https://files.example/d-1.0.0.tar.gz?token=secret", subdirectory = "pkg" }}
sdist = {{ hash = "sha256:dd" }}

[[package]]
name = "e-path"
version = "1.0.0"
source = {{ path = "wheels/e-1.0.0-py3-none-any.whl" }}
wheels = [{{ filename = "e-1.0.0-py3-none-any.whl", hash = "sha256:ee" }}]

[[package]]
name = "f-directory"
version = "1.0.0"
source = {{ directory = "libs/f" }}

[[package]]
name = "g-editable"
source = {{ editable = "libs/g" }}

[[package]]
name = "h-virtual"
version = "0.0.0"
source = {{ virtual = "tools/h" }}
"#
    );
    let e = uv(&content).unwrap();
    let rows: Vec<_> = e
        .packages
        .iter()
        .map(|p| {
            (
                p.name.as_str(),
                p.version.as_str(),
                p.source_kind,
                p.source.as_deref(),
                p.reference_kind,
                p.reference.as_deref(),
                p.is_direct,
            )
        })
        .collect();
    use ReferenceKind::{Commit, Location, Version};
    use SourceKind::{Git, Local, Registry, Url};
    assert_eq!(
        rows,
        [
            (
                "a-registry",
                "1.0.0",
                Some(Registry),
                Some("../local-index"),
                Some(Version),
                None,
                None
            ),
            (
                "b-git",
                "0.1.0",
                Some(Git),
                Some("https://github.com/org/b.git"),
                Some(Commit),
                Some(commit),
                None
            ),
            (
                "c-git-archive",
                "0.2.0",
                Some(Git),
                Some("https://github.com/org/c"),
                Some(Commit),
                Some(commit),
                None
            ),
            (
                "d-url",
                "1.0.0",
                Some(Url),
                Some("https://files.example/d-1.0.0.tar.gz"),
                Some(Location),
                None,
                None
            ),
            (
                "e-path",
                "1.0.0",
                Some(Local),
                Some("wheels/e-1.0.0-py3-none-any.whl"),
                Some(Location),
                None,
                None
            ),
            (
                "f-directory",
                "1.0.0",
                Some(Local),
                Some("libs/f"),
                Some(Location),
                None,
                None
            ),
            (
                "g-editable",
                "",
                Some(Local),
                Some("libs/g"),
                Some(Location),
                None,
                None
            ),
            (
                "h-virtual",
                "0.0.0",
                Some(Local),
                Some("tools/h"),
                Some(Location),
                None,
                None
            ),
        ]
    );
    // Every sdist and wheel hash is recorded whatever the source; md5 and blake2b have no listed algorithm.
    use crate::HashAlgorithm::{Sha256, Sha512};
    let hashes: Vec<_> = e
        .hashes
        .iter()
        .map(|h| {
            (
                e.packages[h.package.unwrap() as usize].name.as_str(),
                h.algorithm,
                h.value.as_str(),
            )
        })
        .collect();
    assert_eq!(
        hashes,
        [
            ("a-registry", None, "md5:00112233445566778899aabbccddeeff"),
            ("a-registry", None, "blake2b:aa"),
            ("a-registry", Some(Sha512), "sha512:bb"),
            ("c-git-archive", Some(Sha256), "sha256:cc"),
            ("d-url", Some(Sha256), "sha256:dd"),
            ("e-path", Some(Sha256), "sha256:ee"),
        ]
    );
}

#[test]
fn uv_git_sources_differing_in_subdirectory_stay_distinct() {
    let commit = "0dacfd662c64cb4ceb16e6cf65a157a8b715b979";
    let a = format!("https://github.com/org/mono?subdirectory=packages%2Fa#{commit}");
    let b = format!("https://github.com/org/mono?subdirectory=packages%2Fb#{commit}");
    let content = format!(
        r#"
version = 1
requires-python = ">=3.11"

[[package]]
name = "app"
version = "0.1.0"
source = {{ editable = "." }}
dependencies = [
    {{ name = "plugin", version = "1.0.0", source = {{ git = "{b}" }} }},
    {{ name = "plugin", version = "1.0.0", source = {{ git = "{a}" }} }},
]

[[package]]
name = "plugin"
version = "1.0.0"
source = {{ git = "{a}" }}

[[package]]
name = "plugin"
version = "1.0.0"
source = {{ git = "{b}" }}
"#
    );
    let e = uv(&content).unwrap();
    assert_eq!(e.packages[1].source, e.packages[2].source);
    assert_eq!(e.packages[1].reference, e.packages[2].reference);
    let targets: Vec<_> = e.requirements.iter().map(|q| q.resolved_to).collect();
    assert_eq!(targets, [Some(2), Some(1)]);

    // The same identity twice is a duplicate package.
    let duplicate = content.replace(&b, &a);
    assert_eq!(
        uv_failure(&duplicate),
        (crate::FileOutcome::Malformed, Some("structure"))
    );
}

#[test]
fn uv_dynamic_version_member_resolves_without_a_version() {
    let content = format!(
        r#"
version = 1
revision = 5
requires-python = ">=3.11"

[manifest]
members = ["dyn", "tool"]

[[package]]
name = "dyn"
source = {{ editable = "packages/dyn" }}
dependencies = [{{ name = "six" }}]

[[package]]
name = "six"
version = "1.16.0"
{PYPI}

[[package]]
name = "tool"
version = "1.0.0"
source = {{ editable = "packages/tool" }}
dependencies = [{{ name = "dyn" }}]
"#
    );
    let e = uv(&content).unwrap();
    let (dyn_index, dyn_package) = package(&e, "dyn");
    assert_eq!(dyn_package.version, "");
    assert_eq!(dyn_package.is_direct, Some(true));
    let q = e.requirements.iter().find(|q| q.name == "dyn").unwrap();
    assert_eq!(
        (q.resolved_to, q.constraint.as_str()),
        (Some(dyn_index), "")
    );
}

#[test]
fn uv_lock_without_members_resolves_root_requirements_by_name_and_states_only_proven_directness() {
    let content = format!(
        r#"
version = 1
revision = 5
requires-python = ">=3.11"

[manifest]
requirements = [{{ name = "httpx", specifier = ">=0.27" }}, {{ name = "tool", git = "https://github.com/org/tool" }}, {{ name = "dup" }}]

[manifest.dependency-groups]
dev = [{{ name = "ruff", specifier = "==0.6.9" }}]

[[package]]
name = "httpx"
version = "0.27.2"
{PYPI}

[[package]]
name = "ruff"
version = "0.6.9"
{PYPI}

[[package]]
name = "workspace-lib"
version = "1.0.0"
source = {{ directory = "." }}

[[package]]
name = "dup"
version = "1.0.0"
{PYPI}

[[package]]
name = "dup"
version = "2.0.0"
source = {{ registry = "https://example.org/simple" }}
"#
    );
    let e = uv(&content).unwrap();
    // A root requirement resolves to the name's only package, which it proves direct; nothing proves the rest transitive.
    let direct: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.is_direct))
        .collect();
    assert_eq!(
        direct,
        [
            ("httpx", Some(true)),
            ("ruff", Some(true)),
            ("workspace-lib", None),
            ("dup", None),
            ("dup", None)
        ]
    );
    let roots: Vec<_> = e
        .requirements
        .iter()
        .map(|q| {
            (
                q.from,
                q.name.as_str(),
                q.constraint.as_str(),
                q.dep_kind,
                q.resolved_to,
                q.reference_kind,
            )
        })
        .collect();
    assert_eq!(
        roots,
        [
            (
                None,
                "httpx",
                ">=0.27",
                Some(DepKind::Runtime),
                Some(0),
                None
            ),
            (None, "tool", "", Some(DepKind::Runtime), None, None),
            (None, "dup", "", Some(DepKind::Runtime), None, None),
            (None, "ruff", "==0.6.9", Some(DepKind::Dev), Some(1), None),
        ]
    );
    assert_eq!(e.requirements[0].resolution, Some(Resolution::LockfileName));
    assert_eq!(e.requirements[1].resolution, None);
}

#[test]
fn uv_any_revision_and_unknown_keys_are_accepted() {
    for header in [
        "version = 1",
        "version = 1\nrevision = 0",
        "version = 1\nrevision = 5",
        "version = 1\nrevision = 9\nfuture-key = true",
    ] {
        let content = format!(
            "{header}\nrequires-python = \">=3.11\"\n\n[[package]]\nname = \"six\"\nversion = \"1.16.0\"\n{PYPI}\nfuture-field = 1\n"
        );
        assert_eq!(uv(&content).unwrap().packages.len(), 1, "{header}");
    }
}

#[test]
fn uv_outcomes() {
    use crate::FileOutcome::{Malformed, UnsupportedFormat};
    let commit = "0dacfd662c64cb4ceb16e6cf65a157a8b715b979";
    let lock = |packages: &str| format!("version = 1\nrequires-python = \">=3.11\"\n{packages}");
    let one = |source: &str| {
        lock(&format!(
            "[[package]]\nname = \"x\"\nversion = \"1.0\"\nsource = {source}\n"
        ))
    };
    assert_eq!(uv_failure("version = [1"), (Malformed, Some("syntax")));
    for unsupported in ["version = 2\n", "revision = 1\n", "version = \"1\"\n"] {
        assert_eq!(
            uv_failure(unsupported),
            (UnsupportedFormat, Some("lockfile-version")),
            "{unsupported}"
        );
    }
    let structure = [
        lock(&format!("[[package]]\nversion = \"1.0\"\n{PYPI}\n")),
        lock("[[package]]\nname = \"x\"\nversion = \"1.0\"\n"),
        one("{ }"),
        one("{ index = \"https://pypi.org/simple\" }"),
        one("{ registry = \"https://pypi.org/simple\", url = \"https://files.example/x.tar.gz\" }"),
        one("{ git = \"https://github.com/org/x?tag=v1\" }"),
        one("{ git = \"https://github.com/org/x#main\" }"),
        lock(&format!("[[package]]\nname = \"x\"\n{PYPI}\n")),
        lock(&format!(
            "[[package]]\nname = \"x\"\nversion = \"1.0\"\n{PYPI}\n[[package]]\nname = \"x\"\nversion = \"1.0\"\n{PYPI}\n"
        )),
        lock(&format!(
            "[[package]]\nname = \"x\"\nversion = \"1.0\"\n{PYPI}\ndependencies = [{{ name = \"y\" }}]\n"
        )),
        lock(&format!(
            "[[package]]\nname = \"x\"\nversion = \"1.0\"\n{PYPI}\ndependencies = [\"y\"]\n"
        )),
        lock(&format!(
            "[[package]]\nname = \"x\"\nversion = \"1.0\"\n{PYPI}\n[package.dev-dependencies]\ndev = []\n[package.dependency-groups]\ndev = []\n"
        )),
    ];
    for content in structure {
        assert_eq!(
            uv_failure(&content),
            (Malformed, Some("structure")),
            "{content}"
        );
    }
    let invalid = [
        one(&format!("{{ git = \"https://[bad#{commit}\" }}")),
        one("{ url = \"https://[bad/x.tar.gz\" }"),
        lock(&format!(
            "[[package]]\nname = \"{}\"\nversion = \"1.0\"\n{PYPI}\n",
            "x".repeat(513)
        )),
        lock(&format!(
            "[[package]]\nname = \"x\"\nversion = \"1.0\"\n{PYPI}\nsdist = {{ hash = \"sha256:{}\" }}\n",
            "a".repeat(256)
        )),
    ];
    for content in invalid {
        assert_eq!(
            uv_failure(&content),
            (Malformed, Some("invalid-value")),
            "{content}"
        );
    }
}

#[test]
fn pipfile_lock_directness_comes_from_the_pipfile_beside_it() {
    let lock = r#"{"_meta": {"pipfile-spec": 6},
  "default": {"requests": {"version": "==2.31.0"}, "certifi": {"version": "==2024.2.2"}, "mkdocs-material": {"version": "==9.7.7"}},
  "develop": {"pytest": {"version": "==8.0.0"}}}"#;
    let pipfile = "[packages]\nRequests = \"*\"\n\"mkdocs_material[imaging]\" = \"*\"\n[dev-packages]\npytest = \"*\"\n";
    let direct = |files: &[(&str, &str)]| -> Vec<Option<bool>> {
        PythonParser
            .parse_lockfile("docs/Pipfile.lock", lock, &crate::checkout::Files(files))
            .unwrap()
            .evidence
            .packages
            .iter()
            .map(|p| p.is_direct)
            .collect()
    };
    assert_eq!(
        // certifi, mkdocs-material, requests, pytest
        direct(&[("docs/Pipfile", pipfile)]),
        [Some(false), Some(true), Some(true), Some(true)]
    );
    assert_eq!(direct(&[]), [None; 4]);
    // A section's packages are direct only when the matching Pipfile section names them.
    let pipfile = "[packages]\nrequests = \"*\"\n[dev-packages]\ncertifi = \"*\"\npytest = \"*\"\n";
    assert_eq!(
        direct(&[("docs/Pipfile", pipfile)]),
        [Some(false), Some(false), Some(true), Some(true)]
    );
    assert_eq!(direct(&[("docs/Pipfile", "[packages\n")]), [None; 4]);
}
