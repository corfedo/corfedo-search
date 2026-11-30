#![allow(dead_code)]
#[path = "../../../../tests/support/artifacts.rs"]
mod artifacts;
use corfedo_indexer::*;
use corfedo_model::*;
pub fn options(output: &std::path::Path) -> BuildOptions {
    BuildOptions {
        content: artifacts::content(),
        committed_at: 1_760_967_125,
        output: output.into(),
        backend: "local".into(),
        key_prefix: StorageKey::new("artifacts".into()).unwrap(),
        exclusions: policy(),
        partition_bytes: 8 * 1024 * 1024,
        repository_name: "acme/service".into(),
        evidence_budget: Default::default(),
        dependencies: true,
        credentials: credentials::CredentialPolicy {
            mask: true,
            fingerprint_key: credentials::FingerprintKey::new([7; 32]),
        },
    }
}

/// A platform-like policy: dropped directories and credential-prone files, stored lockfiles and generated output.
pub fn policy() -> ExclusionPolicy {
    let directories = [
        ".git",
        "node_modules",
        "vendor",
        "dist",
        "obj",
        ".vs",
        ".idea",
    ];
    let stored = [
        "yarn.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "Cargo.lock",
        "go.sum",
        "uv.lock",
        "*.min.js",
        "*.min.css",
        "*.bundle.js",
        "*.chunk.js",
        "*.map",
        "*.Designer.cs",
        "*.generated.cs",
        "*.g.cs",
        "*.csv",
        "*.jsonl",
    ];
    ExclusionPolicy {
        base_excludes: directories
            .iter()
            .map(|d| format!("**/{d}/**"))
            .chain(["**/*.tfstate".to_owned()])
            .collect(),
        stored: stored.iter().map(|p| format!("**/{p}")).collect(),
        ..Default::default()
    }
}

pub fn write(root: &std::path::Path, path: &str, content: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

/// The modules of the module records in the build's partition 0.
pub fn modules(out: &BuildOutput) -> Vec<corfedo_module_extract::ModuleMetadata> {
    let (r, path) = out
        .artifacts
        .iter()
        .find(|(r, _)| r.partition().is_some_and(|p| p.ordinal() == 0))
        .unwrap();
    let reader = corfedo_shard::ShardReader::admit(path, r).unwrap();
    corfedo_discovery::index::ModuleRecords::from_shard(&reader)
        .unwrap()
        .unwrap()
        .modules()
        .to_vec()
}

pub fn credentials(out: &BuildOutput) -> credentials::CredentialsPayload {
    let (r, path) = out
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == ArtifactKind::Credentials)
        .unwrap();
    corfedo_shard::decode_dataset(&std::fs::read(path).unwrap(), r).unwrap()
}

pub fn deps(out: &BuildOutput) -> Dependencies {
    let (r, path) = out
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == ArtifactKind::Dependencies)
        .unwrap();
    corfedo_shard::decode_dataset(&std::fs::read(path).unwrap(), r).unwrap()
}

/// The manifest's count of diagnostics with `code`; 0 when it has none.
pub fn diagnostic_count(out: &BuildOutput, code: &str) -> u64 {
    out.manifest
        .diagnostic_counts()
        .iter()
        .find(|c| c.code == code)
        .map_or(0, |c| c.count)
}

pub fn paths(out: &BuildOutput) -> Vec<String> {
    shard_files(out, |_| true)
}

/// Paths of the files whose content is kept for reading and not searched.
pub fn stored(out: &BuildOutput) -> Vec<String> {
    shard_files(out, |f| f.stored())
}

fn shard_files(out: &BuildOutput, keep: impl Fn(corfedo_shard::FileView) -> bool) -> Vec<String> {
    out.artifacts
        .iter()
        .filter(|(r, _)| r.kind() == ArtifactKind::Shard)
        .flat_map(|(r, path)| {
            corfedo_shard::verify_artifact_semantics(&std::fs::read(path).unwrap()).unwrap();
            let reader = corfedo_shard::ShardReader::open(path, r).unwrap();
            (0..reader.file_count())
                .map(|i| reader.file(i))
                .filter(|f| keep(*f))
                .map(|f| f.path().to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}
