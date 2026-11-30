use super::*;
use crate::inventory_spool::Sorter;
use corfedo_model::StorageKey;
#[path = "../../../../tests/support/artifacts.rs"]
mod artifacts;
fn options(output: &std::path::Path) -> BuildOptions {
    BuildOptions {
        content: artifacts::content(),
        committed_at: 1_760_967_125,
        output: output.into(),
        backend: "local".into(),
        key_prefix: StorageKey::new("artifacts".into()).unwrap(),
        exclusions: Default::default(),
        partition_bytes: 8 * 1024 * 1024,
        repository_name: "acme/modules".into(),
        evidence_budget: Default::default(),
        dependencies: true,
        credentials: crate::credentials::CredentialPolicy {
            mask: true,
            fingerprint_key: crate::credentials::FingerprintKey::new([7; 32]),
        },
    }
}

fn push(sorter: &mut Sorter<ModuleFile>, root: &std::path::Path, path: &str, i: usize) {
    let path = RepositoryPath::new(path.into()).unwrap();
    let metadata = root.join(format!("{i}.json"));
    std::fs::write(
        &metadata,
        serde_json::to_vec(&SpooledFile {
            path: path.clone(),
            language: "rust".into(),
            symbols: vec![],
            imports: vec!["std::io".into()],
            class: Default::default(),
        })
        .unwrap(),
    )
    .unwrap();
    sorter
        .push(
            ModuleFile {
                path,
                metadata,
                content: root.join("content"),
            },
            &Cancellation::default(),
        )
        .unwrap();
}

#[test]
fn module_evidence_is_bounded_per_directory_not_repository() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("content"), "fn main() {}\n").unwrap();
    let mut sorter = Sorter::new().unwrap();
    // The directory accounting alone exceeds the former cumulative 16 MiB cap.
    for i in (0..17_000).rev() {
        push(&mut sorter, root.path(), &format!("d{i:05}/main.rs"), i);
    }
    let cancel = Cancellation::default();
    let sorted = sorter.finish(&cancel).unwrap();
    assert!(sorted.merge_passes >= 2);
    let output = extract(sorted, &options(root.path()), &cancel).unwrap();
    assert_eq!(output.count, 17_000);
    let mut records: serde_json::Value = serde_json::from_slice(&output.records).unwrap();
    let modules: Vec<corfedo_module_extract::ModuleMetadata> =
        serde_json::from_value(records["modules"].take()).unwrap();
    for (i, m) in modules.iter().enumerate() {
        assert_eq!(m.identity.path, format!("d{i:05}"));
        assert_eq!(
            (m.file_count, m.source_file_count, m.total_lines),
            (1, 1, 1)
        );
    }
}

#[test]
fn parent_and_child_evidence_matches_in_memory_extraction() {
    let root = tempfile::tempdir().unwrap();
    let text = "fn main() {}\n";
    std::fs::write(root.path().join("content"), text).unwrap();
    let options = options(root.path());
    let mut expected = ModuleExtractor::new(
        options.content.repository_id,
        options.evidence_budget.clone(),
    );
    let mut sorter = Sorter::new().unwrap();
    for (i, path) in [
        "a.rs",
        "a/a.rs",
        "a/b/child.rs",
        "a/z.rs",
        "a/z.rst",
        "a-/x.rs",
        "docs/readme.rst",
    ]
    .iter()
    .enumerate()
    {
        push(&mut sorter, root.path(), path, i);
        expected
            .add_file(
                &RepositoryPath::new((*path).into()).unwrap(),
                text,
                corfedo_extract::classification::is_source_path(path),
                &[],
                &["std::io".into()],
            )
            .unwrap();
    }
    let cancel = Cancellation::default();
    let output = extract(sorter.finish(&cancel).unwrap(), &options, &cancel).unwrap();
    let modules = serde_json::to_vec(&expected.finish()).unwrap();
    let mut records = br#"{"repository_name":"acme/modules","modules":"#.to_vec();
    records.extend(&modules);
    records.push(b'}');
    assert_eq!(output.records, records);
    assert_eq!(output.count, 4);
}

#[test]
fn module_serialization_budget_and_cancellation_are_enforced() {
    let mut output = ModuleOutput {
        records: vec![0; MAX_METADATA_BYTES - 1],
        count: 0,
        diagnostics: vec![],
    };
    assert!(output.write_all(b"xx").is_err());
    assert_eq!(output.records.len(), MAX_METADATA_BYTES - 1);
    output.write_all(b"}").unwrap();
    let root = tempfile::tempdir().unwrap();
    let cancel = Cancellation::default();
    let sorted = Sorter::<ModuleFile>::new()
        .unwrap()
        .finish(&cancel)
        .unwrap();
    cancel.cancel();
    assert!(extract(sorted, &options(root.path()), &cancel).is_err());
}
