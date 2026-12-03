//! The encoding constants bound the phases of `encode_shard`, computed from the encoded shard:
//! the quadgram phase, the token phase and the container, for source code and for content in
//! which every byte starts a distinct token key.
use super::*;
use corfedo_model::*;
use corfedo_shard::{ArtifactHeader, FileClass, FileInput, decode_sections};

/// The input bytes of `inputs` as a partition counts them (content and spooled symbol metadata)
/// and the phases of their encoding: the quadgram phase and the container without the token
/// postings, against `ENCODING_FACTOR`, and the token phase and the token postings in the
/// container, against `TOKEN_ENTRY_BYTES`.
fn check(label: &str, inputs: Vec<FileInput>) {
    let input: u64 = inputs
        .iter()
        .map(|f| {
            (f.content.len()
                + serde_json::to_vec(&f.symbols).unwrap().len()
                + f.path.as_str().len()) as u64
        })
        .sum();
    let header = ArtifactHeader {
        content: ContentIdentity {
            tenant_id: "10000000-0000-4000-8000-000000000001".parse().unwrap(),
            repository_id: RepositoryId::new(42).unwrap(),
            build: BuildAttemptIdentity {
                build_id: "20000000-0000-4000-8000-000000000001".parse().unwrap(),
                attempt: BuildAttemptNumber::new(3).unwrap(),
            },
            revision: SourceRevision::new("a".repeat(40)).unwrap(),
        },
        artifact_id: "30000000-0000-4000-8000-000000000001".parse().unwrap(),
        kind: ArtifactKind::Shard,
        partition: Some(Partition::new(0, 1).unwrap()),
    };
    let modules = corfedo_module_extract::encode_module_index("acme/repo", &[]).unwrap();
    let bytes = corfedo_shard::encode_shard(&header, inputs, modules).unwrap();
    let (_, ranges) = decode_sections(&bytes).unwrap();
    let len = |id: usize| ranges[id - 1].len() as u64;
    // A posting section's header holds its posting count at offset 24.
    let postings =
        |id: usize| u64::from_le_bytes(bytes[ranges[id - 1].start + 24..][..8].try_into().unwrap());
    let (tables, families) = ((2..=5).map(len).sum::<u64>(), (6..=9).map(len).sum::<u64>());
    let (source, tokens) = (len(10), len(11));
    let pairs = 8 * (6..=9).map(postings).sum::<u64>();
    let entries = postings(11);
    let quadgrams = source + tables + pairs + len(6);
    let container = 2 * (bytes.len() as u64 - tokens);
    assert!(
        quadgrams.max(container) <= ENCODING_FACTOR * input,
        "{label}: {quadgrams} and {container} for {input} input bytes"
    );
    let token_phase = 16 * entries + tokens;
    assert!(
        token_phase.max(2 * tokens) <= TOKEN_ENTRY_BYTES * entries,
        "{label}: {token_phase} and {} for {entries} entries",
        2 * tokens
    );
    assert!(
        (source + tables + families + token_phase).max(container + 2 * tokens)
            <= encoding_bytes(input, entries)
    );
}

fn text(path: &str, content: String) -> FileInput {
    FileInput {
        path: corfedo_model::RepositoryPath::new(path.into()).unwrap(),
        language: "text".into(),
        content: content.into_bytes(),
        symbols: vec![],
        class: FileClass::Searched,
    }
}

#[test]
fn encoding_constants_bound_source_code() {
    let registry = LanguageRegistry::new();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut inputs = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let content = std::fs::read(&path).unwrap();
        let extraction = registry.extract(&name, &content).unwrap();
        inputs.push(FileInput {
            path: corfedo_model::RepositoryPath::new(name).unwrap(),
            language: extraction.language.unwrap_or("text".into()),
            content,
            symbols: extraction.symbols,
            class: FileClass::Searched,
        });
    }
    check("source code", inputs);
}

#[test]
fn encoding_constants_bound_content_where_every_byte_starts_a_distinct_key() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let letters = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let dense: String = (0..256 * 1024)
        .map(|i| {
            let v = next();
            char::from(if i % 2 == 0 {
                letters[(v % 52) as usize]
            } else {
                b'0' + (v % 10) as u8
            })
        })
        .collect();
    let printable: String = (0..256 * 1024)
        .map(|_| char::from(b' ' + (next() % 95) as u8))
        .collect();
    check("dense", vec![text("dense.txt", dense)]);
    check("printable", vec![text("printable.txt", printable)]);
}

fn estimate(root: &std::path::Path, dependencies: bool) -> BuildMemoryEstimate {
    let exclusions = crate::ExclusionPolicy {
        stored: vec!["**/*.lock".into()],
        ..Default::default()
    };
    let cancel = Cancellation::default();
    let inventory = Inventory::scan(
        root,
        &exclusions,
        &corfedo_deps::DepRegistry::new(),
        &cancel,
    )
    .unwrap();
    let output = tempfile::tempdir().unwrap();
    let options = BuildOptions {
        content: corfedo_model::ContentIdentity {
            tenant_id: "10000000-0000-4000-8000-000000000001".parse().unwrap(),
            repository_id: RepositoryId::new(42).unwrap(),
            build: BuildAttemptIdentity {
                build_id: "20000000-0000-4000-8000-000000000001".parse().unwrap(),
                attempt: BuildAttemptNumber::new(1).unwrap(),
            },
            revision: SourceRevision::new("a".repeat(40)).unwrap(),
        },
        committed_at: 0,
        output: output.path().into(),
        backend: "local".into(),
        key_prefix: StorageKey::new("artifacts".into()).unwrap(),
        exclusions,
        partition_bytes: 8 * 1024 * 1024,
        repository_name: "acme/service".into(),
        evidence_budget: Default::default(),
        dependencies,
        credentials: crate::credentials::CredentialPolicy {
            mask: true,
            fingerprint_key: crate::credentials::FingerprintKey::new([7; 32]),
        },
    };
    BuildMemoryEstimate::measure(&inventory, &options, &cancel).unwrap()
}

#[test]
fn the_module_evidence_share_counts_only_files_that_give_module_evidence() {
    let root = tempfile::tempdir().unwrap();
    for name in ["a.lock", "b.lock"] {
        std::fs::write(root.path().join(name), "x".repeat(64 * 1024)).unwrap();
    }
    let credentials = crate::credentials::MAX_RECORDED_BYTES * 2;
    // Stored-only input without the dependencies artifact reserves only the credential dataset.
    let stored = estimate(root.path(), false);
    assert_eq!(stored.dataset_bytes, credentials);
    // The dependencies artifact counts every file read.
    let artifact = estimate(root.path(), true);
    assert!(artifact.dataset_bytes > credentials + 2 * 2 * 64 * 64 * 1024);
    assert_eq!(artifact.encoding_bytes, stored.encoding_bytes);
    std::fs::write(root.path().join("lib.rs"), "pub fn run() {}\n").unwrap();
    let searched = estimate(root.path(), false);
    assert_eq!(
        searched.dataset_bytes,
        credentials + 2 * (16 * 64 + "lib.rs".len() as u64 * 4 + 1024)
    );
}
