//! A build's partition 0 holds its module records, extracted by every build.
mod support;
use corfedo_discovery::index::{ModuleRecords, module_records_resident_bytes};
use corfedo_indexer::*;
use corfedo_model::*;
use corfedo_shard::ShardReader;
use support::*;

fn shards(out: &BuildOutput) -> Vec<ShardReader> {
    out.artifacts
        .iter()
        .filter(|(r, _)| r.kind() == ArtifactKind::Shard)
        .map(|(r, path)| ShardReader::admit(path, r).unwrap())
        .collect()
}

fn files(reader: &ShardReader) -> Vec<String> {
    (0..reader.file_count())
        .map(|ordinal| reader.file(ordinal).path().to_owned())
        .collect()
}

#[test]
fn partition_zero_holds_the_records_and_declares_twice_their_share() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    for i in 0..6 {
        write(
            src.path(),
            &format!("m{i}/lib.rs"),
            &format!("pub fn handler_{i}() {{}}\n{}", "// note\n".repeat(40)),
        );
    }
    let mut o = options(dest.path());
    o.partition_bytes = 1024;
    o.exclusions.max_file_bytes = 1024;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    let readers = shards(&out);
    assert!(readers.len() > 1);
    let records = ModuleRecords::from_shard(&readers[0]).unwrap().unwrap();
    assert_eq!(records.repository_name(), "acme/service");
    assert_eq!(records.modules().len(), 6);
    for (ordinal, reader) in readers.iter().enumerate() {
        let bytes = std::fs::read(&out.artifacts[ordinal].1).unwrap();
        let mut declared = corfedo_shard::shard_resident_bytes(&bytes).unwrap();
        if ordinal == 0 {
            declared += 2 * module_records_resident_bytes(reader.module_records()).unwrap();
        } else {
            assert!(reader.module_records().is_empty());
            assert!(ModuleRecords::from_shard(reader).unwrap().is_none());
        }
        assert_eq!(reader.reference().resident_bytes(), declared);
    }
}

#[test]
fn a_build_without_files_holds_records_without_modules() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let readers = shards(&out);
    assert_eq!(readers.len(), 1);
    assert_eq!(readers[0].file_count(), 0);
    assert_eq!(
        readers[0].module_records(),
        br#"{"repository_name":"acme/service","modules":[]}"#
    );
}

#[test]
fn a_file_that_fits_only_without_the_reserve_starts_partition_one() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    // 10.5 MiB of printable ASCII without letters, digits or `_`: about one distinct quadgram
    // per byte and no token keys, so the encoded bound of about 23 bytes per byte lies between
    // the artifact limit less the module records' reserve and the artifact limit.
    let alphabet: Vec<u8> = (32..127u8)
        .filter(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .collect();
    let mut seed = 7u64;
    let body: Vec<u8> = (0..21 << 19)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            alphabet[(seed % alphabet.len() as u64) as usize]
        })
        .collect();
    let input = corfedo_shard::FileInput {
        path: RepositoryPath::new("dense.txt".into()).unwrap(),
        language: "text".into(),
        content: body.clone(),
        symbols: vec![],
        class: Default::default(),
    };
    let resources = corfedo_shard::FileResources::measure(&input, &mut Vec::new()).unwrap();
    let partition = 32 * 1024 * 1024;
    assert!(corfedo_shard::PartitionResources::new(partition).try_add(&resources));
    assert!(!corfedo_shard::PartitionResources::first(partition).try_add(&resources));
    std::fs::write(src.path().join("dense.txt"), &body).unwrap();
    write(src.path(), "src/lib.rs", "pub fn kept() {}\n");
    let mut o = options(dest.path());
    o.exclusions.max_file_bytes = 24 * 1024 * 1024;
    o.partition_bytes = partition;
    o.dependencies = false;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(out.manifest.diagnostic_counts(), []);
    let readers = shards(&out);
    let partitions: Vec<_> = readers.iter().map(files).collect();
    assert_eq!(
        partitions,
        [
            vec![],
            vec!["dense.txt".to_owned(), "src/lib.rs".to_owned()]
        ]
    );
    let records = ModuleRecords::from_shard(&readers[0]).unwrap().unwrap();
    assert_eq!(records.modules().len(), 1);
    assert_eq!(records.modules()[0].identity.path, "src");
    for (reference, path) in &out.artifacts {
        assert!(reference.size_bytes() <= corfedo_shard::MAX_ARTIFACT_BYTES);
        if reference.kind() == ArtifactKind::Shard {
            corfedo_shard::verify_artifact_semantics(&std::fs::read(path).unwrap()).unwrap();
        }
    }
}

#[test]
fn a_repository_name_the_records_reject_fails_before_any_artifact() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "src/lib.rs", "pub fn run() {}\n");
    for name in [String::new(), "n".repeat(257), "acme\nservice".into()] {
        let dest = tempfile::tempdir().unwrap();
        let output = dest.path().join("output");
        let mut o = options(&output);
        o.repository_name = name;
        assert!(build(src.path(), &o, &Cancellation::default(), |_| {}).is_err());
        assert!(!output.exists());
    }
}
