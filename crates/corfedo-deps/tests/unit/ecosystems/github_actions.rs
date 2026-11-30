use super::*;

fn parse(path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    GithubActionsParser.parse_manifest(path, content)
}

#[test]
fn workflow_references_keep_names_namespaces_and_ref_kinds() {
    let content = r#"
on: push
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683
      - uses: actions/setup-node@v4
      - uses: github/codeql-action/init@main
      - uses: actions/cache@11bd719
      - run: echo
  shared:
    uses: octo-org/ci/.github/workflows/build.yml@v1.2.0
"#;
    let edges = parse(".github/workflows/ci.yml", content).unwrap();
    let rows: Vec<_> = edges
        .iter()
        .map(|e| {
            (
                e.to.name.as_str(),
                e.to.namespace.as_deref(),
                e.to.version.as_str(),
                e.provenance.reference_kind,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "actions/checkout",
                Some("actions/checkout"),
                "11bd71901bbe5b1630ceea73d27597364c9af683",
                Some(ReferenceKind::Commit)
            ),
            (
                "actions/setup-node",
                Some("actions/setup-node"),
                "v4",
                Some(ReferenceKind::Symbolic)
            ),
            (
                "github/codeql-action/init",
                Some("github/codeql-action"),
                "main",
                Some(ReferenceKind::Symbolic)
            ),
            (
                "actions/cache",
                Some("actions/cache"),
                "11bd719",
                Some(ReferenceKind::Symbolic)
            ),
            (
                "octo-org/ci/.github/workflows/build.yml",
                Some("octo-org/ci"),
                "v1.2.0",
                Some(ReferenceKind::Symbolic)
            ),
        ]
    );
    assert!(edges.iter().all(|e| e.dep_kind == DepKind::Build
        && e.to.ecosystem == Ecosystem::GithubActions
        && e.provenance.source_kind == Some(SourceKind::Git)
        && e.provenance.source.is_none()
        && e.provenance.reference.is_none()));
}

#[test]
fn local_docker_and_unpinned_references() {
    let content = r#"
runs:
  using: composite
  steps:
    - uses: ./.github/actions/setup
    - uses: $/tools/lint
    - uses: docker://alpine:3.20
    - uses: docker://ghcr.io/o/i@sha256:0f1e
    - uses: octo-org/action
"#;
    let edges = parse("tools/action.yaml", content).unwrap();
    assert_eq!(edges.len(), 5);
    for (edge, value) in edges
        .iter()
        .zip(["./.github/actions/setup", "$/tools/lint"])
    {
        assert_eq!(edge.to.name, value);
        assert_eq!(edge.to.namespace, None);
        assert_eq!(edge.provenance.source_kind, Some(SourceKind::Local));
        assert_eq!(edge.provenance.source.as_deref(), Some(value));
        assert_eq!(
            edge.provenance.reference_kind,
            Some(ReferenceKind::Location)
        );
    }
    assert_eq!(
        (
            edges[2].to.ecosystem,
            edges[2].to.name.as_str(),
            edges[2].to.version.as_str()
        ),
        (Ecosystem::Docker, "alpine", "3.20")
    );
    assert_eq!(
        edges[2].provenance.reference_kind,
        Some(ReferenceKind::Symbolic)
    );
    assert_eq!(edges[3].to.name, "ghcr.io/o/i");
    assert_eq!(
        edges[3].provenance.reference_kind,
        Some(ReferenceKind::Digest)
    );
    assert_eq!(
        edges[3].provenance.reference.as_deref(),
        Some("sha256:0f1e")
    );
    assert_eq!(edges[4].to.version, "");
    assert_eq!(edges[4].provenance.reference_kind, None);
}

#[test]
fn workflow_uses_name_their_job_and_action_steps_name_none() {
    let workflow = "jobs:\n  build:\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/cache@v4\n  \
                    7:\n    uses: org/repo/.github/workflows/w.yml@main\n";
    let contexts: Vec<_> = parse(".github/workflows/ci.yml", workflow)
        .unwrap()
        .into_iter()
        .map(|e| e.context)
        .collect();
    assert_eq!(
        contexts,
        [Some("build".into()), Some("build".into()), Some("7".into())]
    );
    let composite = "runs:\n  using: composite\n  steps:\n    - uses: actions/checkout@v4\n";
    assert_eq!(parse("action.yml", composite).unwrap()[0].context, None);
}

#[test]
fn non_composite_actions_and_jobs_without_uses_yield_nothing() {
    let node = "runs:\n  using: node20\n  main: index.js\n";
    assert!(parse("action.yml", node).unwrap().is_empty());
    let workflow = "jobs:\n  a:\n    runs-on: x\n    steps:\n      - run: make\n";
    assert!(
        parse(".github/workflows/a.yml", workflow)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn malformed_structure_and_unknown_forms_are_errors() {
    let structure = [
        (".github/workflows/a.yml", "on: push\n"),
        (".github/workflows/a.yml", "jobs: [1]\n"),
        (".github/workflows/a.yml", "jobs:\n  a: 1\n"),
        (".github/workflows/a.yml", "jobs:\n  a:\n    steps: 1\n"),
        (".github/workflows/a.yml", "jobs:\n  a:\n    steps: [1]\n"),
        (".github/workflows/a.yml", "jobs:\n  a:\n    uses: [x]\n"),
        ("action.yml", "name: x\n"),
        ("action.yml", "runs:\n  using: composite\n  steps: {}\n"),
    ];
    for (path, content) in structure {
        assert!(
            matches!(parse(path, content), Err(DepParseError::Structure { .. })),
            "{content}"
        );
    }
    assert!(matches!(
        parse(".github/workflows/a.yml", "jobs: [\n"),
        Err(DepParseError::ParseFailure { .. })
    ));
    for uses in [
        "${{ matrix.action }}",
        "actions",
        "actions/checkout@",
        "act ions/checkout@v4",
        "actions/checkout/@v4",
        "../up",
        "./",
        "docker://",
        "https://github.com/actions/checkout@v4",
    ] {
        let content = format!("jobs:\n  a:\n    steps:\n      - uses: '{uses}'\n");
        assert!(
            matches!(
                parse(".github/workflows/a.yml", &content),
                Err(DepParseError::UsesForm { .. })
            ),
            "{uses}"
        );
    }
}
