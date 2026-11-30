//! The output corpus: a committed source tree is indexed and one SHA-256 over every artifact and the manifest is
//! compared with the digest recorded for `OUTPUT_REVISION` in `tests/fixtures/output-corpus/output.json`.
//!
//! After incrementing `OUTPUT_REVISION`, run with `CORFEDO_UPDATE_OUTPUT_DIGEST=1` to record the new revision and
//! digest. Token-shaped values are built at runtime from `@@name@@` placeholders, so the corpus holds no literal
//! credential.
use corfedo_indexer::*;
use corfedo_model::*;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
mod support;

const UPDATE: &str = "CORFEDO_UPDATE_OUTPUT_DIGEST";

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Recorded {
    revision: u32,
    digest: String,
}

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/output-corpus")
}

/// Deterministic alphanumeric text.
fn random(n: usize, seed: u64) -> String {
    let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut state = seed;
    (0..n)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            alphabet[(state >> 33) as usize % alphabet.len()] as char
        })
        .collect()
}

fn placeholder(name: &str) -> String {
    match name {
        "github-pat" => format!("{}{}", "gh", "p_") + &random(36, 1),
        "private-key" => {
            let body: Vec<_> = (0..4)
                .map(|i| format!("  {}", random(64, 10 + i)))
                .collect();
            format!(
                "  -----{} RSA PRIVATE KEY-----\n{}\n  -----{} RSA PRIVATE KEY-----",
                "BEGIN",
                body.join("\n"),
                "END"
            )
        }
        _ => panic!("unknown placeholder {name}"),
    }
}

/// Copies the corpus source to `target`, replacing placeholders.
fn expand(source: &Path, target: &Path) {
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let to = target.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir(&to).unwrap();
            expand(&entry.path(), &to);
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let mut parts = text.split("@@");
        let mut out = parts.next().unwrap().to_owned();
        while let (Some(name), Some(rest)) = (parts.next(), parts.next()) {
            out += &placeholder(name);
            out += rest;
        }
        std::fs::write(to, out).unwrap();
    }
}

/// SHA-256 over every artifact in manifest order, then the manifest, each prefixed with its length.
fn digest(out: &BuildOutput) -> String {
    let mut hash = Sha256::new();
    for path in out
        .artifacts
        .iter()
        .map(|(_, path)| path)
        .chain([&out.manifest_path])
    {
        let bytes = std::fs::read(path).unwrap();
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn corpus_output_matches_the_recorded_output_revision() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    expand(&corpus().join("source"), source.path());
    let out = build(
        source.path(),
        &support::options(output.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();

    // The corpus covers every artifact kind and every kind of credential, and a made-up value stays unmasked.
    assert_eq!(out.manifest.output_revision(), OUTPUT_REVISION);
    let kinds: std::collections::BTreeSet<_> = out
        .artifacts
        .iter()
        .map(|(r, _)| format!("{:?}", r.kind()))
        .chain([format!("{:?}", out.manifest_reference.kind())])
        .collect();
    assert_eq!(
        kinds.into_iter().collect::<Vec<_>>(),
        ["BuildManifest", "Credentials", "Dependencies", "Shard"]
    );
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Complete);
    assert_eq!(out.manifest.credentials(), DatasetStatus::Complete);
    let rules: std::collections::BTreeSet<_> = support::credentials(&out)
        .files
        .into_iter()
        .flat_map(|f| f.detections.into_iter().map(|d| d.rule))
        .collect();
    assert_eq!(
        rules.into_iter().collect::<Vec<_>>(),
        ["github-pat", "private-key", "url-password"]
    );
    let readme = std::fs::read_to_string(source.path().join("README.md")).unwrap();
    assert!(readme.contains("example-key-not-real"));

    let actual = Recorded {
        revision: OUTPUT_REVISION,
        digest: digest(&out),
    };
    let file = corpus().join("output.json");
    let recorded: Option<Recorded> = std::fs::read(&file)
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap());
    let update = std::env::var_os(UPDATE).is_some();
    match recorded {
        Some(recorded) if recorded == actual => {}
        Some(recorded) if recorded.revision == OUTPUT_REVISION => panic!(
            "output changed: bump OUTPUT_REVISION (recorded {}, actual {})",
            recorded.digest, actual.digest
        ),
        Some(recorded) if recorded.revision > OUTPUT_REVISION => panic!(
            "OUTPUT_REVISION {OUTPUT_REVISION} is below the recorded revision {}",
            recorded.revision
        ),
        _ if update => {
            std::fs::write(&file, serde_json::to_string_pretty(&actual).unwrap() + "\n").unwrap();
        }
        _ => panic!(
            "OUTPUT_REVISION is {OUTPUT_REVISION} and the output has no recorded digest; run with {UPDATE}=1 to record {}",
            actual.digest
        ),
    }
}

#[test]
fn a_manifest_without_an_output_revision_reads_as_zero() {
    let source = tempfile::tempdir().unwrap();
    let output = tempfile::tempdir().unwrap();
    let out = build(
        source.path(),
        &support::options(output.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let mut json = serde_json::to_value(&out.manifest).unwrap();
    assert_eq!(json["output_revision"], OUTPUT_REVISION);
    json.as_object_mut().unwrap().remove("output_revision");
    let manifest: BuildManifest = serde_json::from_value(json).unwrap();
    assert_eq!(manifest.output_revision(), 0);
}
