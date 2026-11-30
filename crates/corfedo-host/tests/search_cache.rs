#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::cache::Cache;
use support::*;

#[test]
fn recovered_integrity_requires_semantic_validation_before_serving() {
    use corfedo_model::ArtifactReference;
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 38, &[("a.rs", "fn alpha() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let mut bytes = std::fs::read(path).unwrap();
    let (_, ranges) = corfedo_shard::decode_sections(&bytes).unwrap();
    bytes[ranges[2].start] = 0xff;
    let reference = ArtifactReference::new(
        reference.id(),
        reference.content().clone(),
        reference.kind(),
        reference.format(),
        reference.partition(),
        Sha256::digest(&bytes).into(),
        bytes.len() as u64,
        reference.location().clone(),
        reference.resident_bytes(),
    )
    .unwrap();
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let record = corfedo_host::search::cache::CacheRecord {
        reference,
        file: "invalid-source.corfedo".into(),
    };
    std::fs::write(cache.path(&record), bytes).unwrap();
    std::fs::write(
        cache.root().join("invalid-source.corfedo.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let recovered = cache.recover(1024 * 1024).unwrap();
    assert_eq!(recovered.len(), 1);
    assert!(
        cache
            .open_verified(&recovered[&record.reference.id()])
            .is_err()
    );
}

#[test]
fn recovery_verifies_records_without_filename_authority() {
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 30, &[("a.rs", "fn alpha() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    std::fs::copy(path, &stage).unwrap();
    let record = cache.commit(&stage, reference.clone()).unwrap();
    let metadata = cache.root().join(format!("{}.json", record.file));
    std::fs::rename(
        &metadata,
        cache.root().join("display-name-is-not-identity.json"),
    )
    .unwrap();
    let recovered = cache.recover(1024 * 1024).unwrap();
    assert_eq!(recovered[&reference.id()].reference, *reference);
    let reader = corfedo_shard::ShardReader::open(&cache.path(&record), reference).unwrap();
    assert_eq!(reader.file_count() as usize, 1);
}

#[test]
fn corrupted_metadata_identity_size_version_and_interrupted_staging_are_rejected() {
    for mutation in 0..5 {
        let root = tempfile::tempdir().unwrap();
        let output = build(root.path(), 31, &[("a.rs", "fn alpha() {}")], 4096);
        let (reference, path) = &output.artifacts[0];
        let cache = Cache::open(root.path().join("cache")).unwrap();
        let stage = root.path().join("stage");
        std::fs::copy(path, &stage).unwrap();
        let record = cache.commit(&stage, reference.clone()).unwrap();
        let metadata = cache.root().join(format!("{}.json", record.file));
        if matches!(mutation, 1..=3) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(cache.path(&record), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        match mutation {
            0 => {
                std::fs::write(&metadata, b"{").unwrap();
            }
            1 => {
                // The identity record's repository id.
                let mut bytes = std::fs::read(cache.path(&record)).unwrap();
                let (_, ranges) = corfedo_shard::decode_sections(&bytes).unwrap();
                bytes[ranges[0].start + 56] ^= 1;
                std::fs::write(cache.path(&record), bytes).unwrap();
            }
            2 => {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(cache.path(&record))
                    .unwrap()
                    .set_len(12)
                    .unwrap();
            }
            3 => {
                let mut bytes = std::fs::read(cache.path(&record)).unwrap();
                bytes[8] = 99;
                std::fs::write(cache.path(&record), bytes).unwrap();
            }
            _ => {
                let mut value = serde_json::to_value(&record).unwrap();
                value["reference"]["content"]["repository_id"] = serde_json::json!(99);
                std::fs::write(&metadata, serde_json::to_vec(&value).unwrap()).unwrap();
            }
        }
        std::fs::create_dir(cache.root().join("interrupted-stage")).unwrap();
        std::fs::write(cache.root().join("uncommitted.corfedo"), b"orphan").unwrap();
        assert!(cache.recover(1024 * 1024).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(cache.root()).unwrap().count(), 0);
    }
}

#[test]
fn recovery_does_not_rehash_admitted_artifacts() {
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 33, &[("a.rs", "fn alpha() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    std::fs::copy(path, &stage).unwrap();
    let record = cache.commit(&stage, reference.clone()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(cache.path(&record), std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut bytes = std::fs::read(cache.path(&record)).unwrap();
    let n = bytes.len();
    bytes[n - 1] ^= 1;
    std::fs::write(cache.path(&record), &bytes).unwrap();
    // The checksum was checked when the record was committed; recovery and loads check
    // the container, identity and records only.
    let recovered = cache.recover(1024 * 1024).unwrap();
    assert_eq!(recovered[&reference.id()].reference, *reference);
    assert!(cache.open_verified(&record).is_ok());
    let stage = root.path().join("stage-again");
    std::fs::write(&stage, &bytes).unwrap();
    assert!(cache.commit(&stage, reference.clone()).is_err());
}

#[test]
fn cache_write_rename_failure_and_reader_lifetime() {
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 32, &[("a.rs", "fn alpha() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    std::fs::copy(path, &stage).unwrap();
    let record = cache.commit(&stage, reference.clone()).unwrap();
    let reader = corfedo_shard::ShardReader::open(&cache.path(&record), reference).unwrap();
    cache.evict(&record).unwrap();
    assert_eq!(reader.file_count() as usize, 1);
    std::fs::remove_dir(cache.root()).unwrap();
    std::fs::write(cache.root(), b"not-directory").unwrap();
    std::fs::copy(path, &stage).unwrap();
    assert!(cache.commit(&stage, reference.clone()).is_err());
}

#[test]
fn authority_corruption_and_capacity_fail_closed() {
    let root = tempfile::tempdir().unwrap();
    let empty = Cache::open(root.path().join("empty-cache")).unwrap();
    assert!(empty.recover(1024).unwrap().is_empty());
    let config = node_config(root.path());
    std::fs::create_dir_all(&config.common.data_dir).unwrap();
    std::fs::write(config.common.data_dir.join("authority.pb"), b"{}").unwrap();
    assert!(corfedo_host::search::Node::open(config, Default::default()).is_err());
    let mut config = node_config(root.path());
    config.transfer_bytes = 0;
    assert!(config.validate().is_err());
}

#[test]
fn crash_after_data_rename_before_metadata_commit_recovers_only_committed_records() {
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 33, &[("a.rs", "fn alpha() {}")], 4096);
    let (reference, source) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    std::fs::copy(source, &stage).unwrap();
    let committed = cache.commit(&stage, reference.clone()).unwrap();
    std::fs::copy(source, &stage).unwrap();
    let interrupted = cache.commit(&stage, reference.clone()).unwrap();
    std::fs::remove_file(cache.root().join(format!("{}.json", interrupted.file))).unwrap();
    let recovered = cache.recover(1024 * 1024).unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[&reference.id()].file, committed.file);
    assert!(cache.path(&committed).exists());
    assert!(!cache.path(&interrupted).exists());
}

#[test]
fn verified_commit_transfers_shard_ownership_and_refuses_other_kinds() {
    use corfedo_model::ArtifactKind;
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 34, &[("a.rs", "fn alpha() {}")], 4096);
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let mut shards = 0;
    for (reference, source) in &output.artifacts {
        let stage = root.path().join(format!("stage-{}", reference.id()));
        std::fs::copy(source, &stage).unwrap();
        if reference.kind() != ArtifactKind::Shard {
            assert!(cache.commit_verified(&stage, reference.clone()).is_err());
            continue;
        }
        let (record, reader) = cache.commit_verified(&stage, reference.clone()).unwrap();
        assert!(!stage.exists());
        assert!(cache.path(&record).exists());
        assert_eq!(reader.reference(), reference);
        assert_eq!(
            Some(reader.file(0).content()),
            Some(b"fn alpha() {}".as_slice())
        );
        assert!(cache.open_verified(&record).is_ok());
        std::fs::remove_file(cache.path(&record)).unwrap();
        std::fs::write(cache.path(&record), b"corrupt replacement generation").unwrap();
        assert!(cache.open_verified(&record).is_err());
        cache.evict(&record).unwrap();
        shards += 1;
    }
    assert_eq!(shards, 1);
    assert!(
        output
            .artifacts
            .iter()
            .any(|(a, _)| a.kind() != ArtifactKind::Shard)
    );
}

#[test]
fn retired_batch_retry_and_recovery_preserve_new_commit_generations() {
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 603, &[("a.rs", "pub fn retained() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    let commit = || {
        std::fs::copy(path, &stage).unwrap();
        cache.commit(&stage, reference.clone()).unwrap()
    };
    let first = commit();
    let second = commit();
    let replacement = commit();
    let old_reader = corfedo_shard::ShardReader::open(&cache.path(&first), reference).unwrap();
    // Deterministic failure after metadata removal: a directory cannot be unlinked
    // as a file. Keep its bytes to restore it for the retry.
    let blocked = cache.path(&second);
    let saved = root.path().join("saved");
    std::fs::rename(&blocked, &saved).unwrap();
    std::fs::create_dir(&blocked).unwrap();
    assert!(cache.evict_batch(&[first.clone(), second.clone()]).is_err());
    assert!(!cache.path(&first).exists());
    assert!(!cache.root().join(format!("{}.json", second.file)).exists());
    assert!(cache.path(&replacement).exists());
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::rename(&saved, &blocked).unwrap();
    cache.evict_batch(&[first.clone(), second.clone()]).unwrap();
    cache.evict_batch(&[first, second]).unwrap();
    assert_eq!(old_reader.file_count() as usize, 1);
    assert_eq!(
        cache.recover(1024 * 1024).unwrap()[&reference.id()].file,
        replacement.file
    );
    cache.verify(&replacement).unwrap();

    // A crash after durable metadata removal leaves orphan data. Recovery removes
    // that generation without discarding the complete current generation.
    let interrupted = commit();
    corfedo_runtime::durable::remove(&cache.root().join(format!("{}.json", interrupted.file)))
        .unwrap();
    let recovered = Cache::open(cache.root().to_owned())
        .unwrap()
        .recover(1024 * 1024)
        .unwrap();
    assert_eq!(recovered[&reference.id()].file, replacement.file);
    assert!(!cache.path(&interrupted).exists());
}

#[test]
fn committed_generations_are_read_only_and_unlink_preserves_mapped_bytes() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 704, &[("a.rs", "fn retained() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    {
        use std::io::Write;
        let mut writer = std::fs::File::create(&stage).unwrap();
        writer.write_all(&std::fs::read(path).unwrap()).unwrap();
        writer.sync_all().unwrap();
    }
    let first = cache.commit(&stage, reference.clone()).unwrap();
    assert!(!stage.exists());
    assert_eq!(
        std::fs::metadata(cache.path(&first))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o444
    );
    let reader = corfedo_shard::ShardReader::open(&cache.path(&first), reference).unwrap();
    let bytes = reader.file(0).content().to_vec();
    cache.evict_batch(std::slice::from_ref(&first)).unwrap();
    assert!(!cache.path(&first).exists());
    assert_eq!(reader.file(0).content(), bytes);
    std::fs::copy(path, &stage).unwrap();
    let second = cache.commit(&stage, reference.clone()).unwrap();
    assert_ne!(first.file, second.file);
    assert_eq!(
        std::fs::metadata(cache.path(&second))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o444
    );
    assert_eq!(reader.file(0).content(), bytes);
}

#[test]
fn recovery_unlinks_baseline_layout_even_with_valid_provenance_and_checksum() {
    use corfedo_model::*;
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 705, &[("a.rs", "fn old() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let current = std::fs::read(path).unwrap();
    let (header, _) = corfedo_shard::decode_sections(&current).unwrap();
    let sections = [
        serde_json::to_vec(&serde_json::json!({
            "content": header.content,
            "artifact_id": header.artifact_id,
            "kind": header.kind,
            "partition": header.partition,
        }))
        .unwrap(),
        b"[]".to_vec(),
        Vec::new(),
        0u32.to_le_bytes().to_vec(),
        0u32.to_le_bytes().to_vec(),
    ];
    let mut bytes = corfedo_shard::MAGIC.to_vec();
    for n in [1u32, 3, 5, 0] {
        bytes.extend(n.to_le_bytes());
    }
    let mut offset = 24 + 5 * 24;
    for (i, section) in sections.iter().enumerate() {
        bytes.extend((i as u32 + 1).to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes.extend((offset as u64).to_le_bytes());
        bytes.extend((section.len() as u64).to_le_bytes());
        offset += section.len();
    }
    for section in sections {
        bytes.extend(section);
    }
    let reference = ArtifactReference::new(
        reference.id(),
        reference.content().clone(),
        reference.kind(),
        reference.format(),
        reference.partition(),
        Sha256::digest(&bytes).into(),
        bytes.len() as u64,
        reference.location().clone(),
        reference.resident_bytes(),
    )
    .unwrap();
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let record = corfedo_host::search::cache::CacheRecord {
        reference,
        file: "baseline.corfedo".into(),
    };
    std::fs::write(cache.path(&record), bytes).unwrap();
    std::fs::write(
        cache.root().join("baseline.corfedo.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    assert!(cache.recover(1024 * 1024).unwrap().is_empty());
    assert!(!cache.path(&record).exists());
    assert!(!cache.root().join("baseline.corfedo.json").exists());
}
