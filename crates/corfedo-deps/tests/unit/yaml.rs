use std::time::Instant;

use super::*;
use crate::registry::Extraction;
use crate::{DepRegistry, FileOutcome, Isolated};

const USES: &str = "org/repo/.github/workflows/w.yml@v1";

const PNPM: &str = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      a:\n        specifier: ^1.0.0\n        \
                    version: 1.0.0\n\npackages:\n\n  a@1.0.0:\n    resolution: {integrity: sha512-a}\n\nsnapshots:\n\n  \
                    a@1.0.0: {}\n";

fn extract(path: &str, content: &str) -> Extraction {
    DepRegistry::new()
        .extract_file(path, content, &Isolated)
        .unwrap()
}

fn failure(path: &str, content: &str) -> (FileOutcome, Option<&'static str>) {
    let failure = extract(path, content).result.unwrap_err();
    (failure.outcome, failure.code)
}

const SYNTAX: (FileOutcome, Option<&str>) = (FileOutcome::Malformed, Some("syntax"));
const STRUCTURE: (FileOutcome, Option<&str>) = (FileOutcome::Malformed, Some("structure"));

/// A pnpm v9 lockfile of `packages` packages whose entries all refer to shared anchors: the first package's `engines`,
/// and the `dependencies` of every tenth package for the nine after it.
fn anchored_lockfile(packages: usize) -> String {
    let mut s = String::from(
        "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      pkg-0:\n        specifier: 1.0.0\n        \
         version: 1.0.0\n\npackages:\n\n",
    );
    for i in 0..packages {
        if i == 0 {
            s += &format!(
                "  pkg-0@1.0.0:\n    resolution: {{integrity: sha512-{}}}\n    engines: &engines {{node: '>=18'}}\n\n",
                "A".repeat(20)
            );
        } else {
            s += &format!(
                "  pkg-{i}@1.0.0:\n    resolution: {{integrity: sha512-{i:020}}}\n    engines: *engines\n\n"
            );
        }
    }
    s += "snapshots:\n\n";
    for i in 0..packages {
        if i % 10 == 0 {
            s += &format!("  pkg-{i}@1.0.0:\n    dependencies: &d{i}\n");
            for k in 1..=3 {
                s += &format!("      pkg-{}: 1.0.0\n", (i + k) % packages);
            }
            s += "\n";
        } else {
            s += &format!("  pkg-{i}@1.0.0:\n    dependencies: *d{}\n\n", i - i % 10);
        }
    }
    s
}

#[test]
fn plain_scalars_resolve_by_the_core_schema() {
    let data = from_str(
        "a: 010\nb: 0755\nc: -007\nd: 00.5\ne: 0x10\nf: 1_000\ng: 0X1F\nh: 1.10\ni: 6.0\nj: 1e3\nk: 1e-7\nl: yes\n\
         m: ~\nn: 0o17\no: 18446744073709551615\np: -1\nq: .inf\nr: true\ns: \"1\"\nt: !local 1\n",
    )
    .unwrap();
    let shown: Vec<String> = data
        .as_mapping()
        .unwrap()
        .iter()
        .map(|(_, value)| match value {
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => format!("number {n}"),
            Value::String(s) => format!("{s:?}"),
            Value::Tagged(_) => format!("tagged {:?}", value.as_str()),
            Value::Sequence(_) | Value::Mapping(_) => unreachable!(),
        })
        .collect();
    assert_eq!(
        shown,
        [
            "\"010\"",
            "\"0755\"",
            "\"-007\"",
            "number 0.5",
            "number 16",
            "\"1_000\"",
            "\"0X1F\"",
            "number 1.1",
            "number 6.0",
            "number 1000.0",
            "number 1e-7",
            "\"yes\"",
            "null",
            "number 15",
            "number 18446744073709551615",
            "number -1",
            "number .inf",
            "true",
            "\"1\"",
            "tagged None",
        ]
    );
}

#[test]
fn numeric_job_ids_name_their_context_by_the_number() {
    let ids = [
        "1", "1.10", "010", "0x10", "1_000", "0X1F", "6.0", "1e3", "-007", "1e-7", "0o17", "+12",
        "1e21", "00.5",
    ];
    let jobs: String = ids
        .iter()
        .map(|id| format!("  {id}:\n    uses: {USES}\n"))
        .collect();
    let e = extract(
        ".github/workflows/ci.yml",
        &format!("on: push\njobs:\n{jobs}"),
    )
    .result
    .unwrap();
    let contexts: Vec<&str> = e.contexts.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        contexts,
        [
            "1", "1.1", "010", "16", "1_000", "0X1F", "6.0", "1000.0", "-007", "1e-7", "15", "12",
            "1e21", "0.5",
        ]
    );
}

#[test]
fn other_keys_are_neither_job_ids_nor_package_names() {
    for key in ["true", "~", "[a]", "{a: 1}", "!t x"] {
        let workflow = format!("on: push\njobs:\n  {key}:\n    uses: {USES}\n");
        assert_eq!(
            failure(".github/workflows/ci.yml", &workflow),
            STRUCTURE,
            "{key}"
        );
    }
    let manifest = |key: &str| {
        format!(
            "name: app\nruntime: nodejs\npackages:\n  {key}: https://github.com/acme/pkg@v1.0.0\n"
        )
    };
    for key in ["1", "1.5", "true", "~"] {
        assert_eq!(failure("Pulumi.yaml", &manifest(key)), STRUCTURE, "{key}");
    }
    let e = extract("Pulumi.yaml", &manifest("010")).result.unwrap();
    assert_eq!(e.requirements[0].name, "010");
}

#[test]
fn merge_keys_are_ordinary_keys() {
    let data = from_str("base: &b {a: 1}\nx:\n  <<: *b\n  a: 2\n").unwrap();
    let keys: Vec<_> = data
        .get("x")
        .unwrap()
        .as_mapping()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(keys, [&Value::from("<<"), &Value::from("a")]);
    let workflow = format!(
        "x: &d {{uses: {USES}}}\non: push\njobs:\n  a:\n    <<: *d\n  b:\n    <<: *d\n    uses: {USES}\n"
    );
    let e = extract(".github/workflows/ci.yml", &workflow)
        .result
        .unwrap();
    assert_eq!(e.requirements.len(), 1);
    assert_eq!(e.contexts[0].name, "b");
    let pubspec = "name: app\nbase: &b {http: ^1.0.0}\ndependencies:\n  <<: *b\n  path: ^1.9.0\n";
    let e = extract("pubspec.yaml", pubspec).result.unwrap();
    let names: Vec<&str> = e.requirements.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["<<", "path"]);
}

#[test]
fn a_repeated_key_fails_the_file() {
    for (path, content) in [
        (
            "pubspec.yaml",
            "name: app\ndependencies:\n  http: ^1.0.0\n  http: ^1.1.0\n",
        ),
        (
            "Pulumi.json",
            r#"{"name": "app", "packages": {"a": "https://github.com/acme/a@v1", "a": "https://github.com/acme/b@v1"}}"#,
        ),
        (
            "pnpm-lock.yaml",
            "lockfileVersion: '9.0'\nlockfileVersion: '9.0'\n",
        ),
    ] {
        assert_eq!(failure(path, content), SYNTAX, "{content}");
    }
}

#[test]
fn a_byte_order_mark_before_the_document_is_skipped() {
    let data = from_str("\u{feff}a: 1\n").unwrap();
    assert_eq!(data.get("a"), Some(&Value::Number(Number::Positive(1))));
    let manifest = "\u{feff}packages: {a: https://github.com/acme/a@v1.0.0}\n";
    let e = extract("Pulumi.yaml", manifest).result.unwrap();
    assert_eq!(e.requirements.len(), 1);
}

#[test]
fn a_pnpm_lockfile_holds_at_most_two_documents() {
    let env = "---\nlockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    configDependencies:\n      c:\n        \
               specifier: 1.0.0\n        version: 1.0.0\n";
    let two = format!("{env}\n---\n{PNPM}");
    let e = extract("pnpm-lock.yaml", &two).result.unwrap();
    assert_eq!(
        (e.packages.len(), e.requirements[0].name.as_str()),
        (1, "a")
    );
    for content in [
        format!("{two}\n---\n{PNPM}"),
        format!("{two}\n---\nlockfileVersion: [\n"),
        format!("{PNPM}{}", "---\n".repeat(1000)),
    ] {
        assert_eq!(failure("pnpm-lock.yaml", &content), STRUCTURE);
    }
}

#[test]
fn anchors_used_many_times_resolve() {
    let e = extract("pnpm-lock.yaml", &anchored_lockfile(2000))
        .result
        .unwrap();
    assert_eq!(
        (e.packages.len(), e.requirements.len(), e.hashes.len()),
        (2000, 6001, 2000)
    );
}

#[test]
fn a_lockfile_near_the_size_limit_parses() {
    let content = anchored_lockfile(55_464);
    assert!(
        (MAX_DEPENDENCY_FILE_BYTES - 1024..=MAX_DEPENDENCY_FILE_BYTES).contains(&content.len())
    );
    let e = extract("pnpm-lock.yaml", &content).result.unwrap();
    assert_eq!(
        (e.packages.len(), e.requirements.len(), e.hashes.len()),
        (55_464, 166_393, 55_464)
    );
}

#[test]
fn nesting_deeper_than_128_levels_fails_the_file() {
    let nested = |levels: usize| {
        format!(
            "packages: {{}}\nx: {}{}\n",
            "[".repeat(levels - 1),
            "]".repeat(levels - 1)
        )
    };
    // A debug build takes several times the stack per level that a release build takes.
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            assert!(extract("Pulumi.yaml", &nested(128)).result.is_ok());
            assert_eq!(failure("Pulumi.yaml", &nested(129)), SYNTAX);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn zero_and_negative_zero_are_one_key() {
    let error = from_str("{0.0: a, -0.0: b}").unwrap_err();
    assert!(
        error.to_string().contains("duplicate mapping key"),
        "{error}"
    );
    let workflow =
        format!("on: push\njobs:\n  0.0:\n    uses: {USES}\n  -0.0:\n    uses: {USES}\n");
    assert_eq!(failure(".github/workflows/ci.yml", &workflow), SYNTAX);
}

#[test]
fn keys_that_differ_only_in_number_kinds_insert_in_linear_time() {
    // Each key maps `0` and `0.0` to the same number, so its two entries differ only in the kind of their key.
    let fastest = |keys: usize| {
        let input: String = (0..keys)
            .map(|i| format!("{{0: {i}, 0.0: {i}}}: 0\n"))
            .collect();
        (0..3)
            .map(|_| {
                let started = Instant::now();
                assert_eq!(from_str(&input).unwrap().as_mapping().unwrap().len(), keys);
                started.elapsed()
            })
            .min()
            .unwrap()
    };
    let (few, many) = (fastest(2_000), fastest(16_000));
    // Eight times the keys take about eight times as long when insertion is linear and 64 times when it is quadratic.
    assert!(
        many < few * 24,
        "{few:?} for 2,000 keys, {many:?} for 16,000"
    );
}

#[test]
fn a_dense_file_of_the_maximum_size_exceeds_the_node_limit() {
    // Every `:` in the sequence is a mapping of a null key to a null value: three nodes for two bytes.
    let dense = format!("[{}]", ":,".repeat(MAX_DEPENDENCY_FILE_BYTES / 2 - 1));
    assert_eq!(dense.len(), MAX_DEPENDENCY_FILE_BYTES);
    let breach = match from_str(&dense) {
        Err(Error::Budget { breach, .. }) => Some(breach),
        _ => None,
    };
    assert!(
        matches!(breach, Some(BudgetBreach::Nodes { .. })),
        "{breach:?}"
    );
}
