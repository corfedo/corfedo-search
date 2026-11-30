use corfedo_model::*;
fn content() -> ContentIdentity {
    ContentIdentity {
        tenant_id: "11111111-2222-4333-8444-555555555555".parse().unwrap(),
        repository_id: RepositoryId::new(42).unwrap(),
        build: BuildAttemptIdentity {
            build_id: "21111111-2222-4333-8444-555555555555".parse().unwrap(),
            attempt: BuildAttemptNumber::new(2).unwrap(),
        },
        revision: SourceRevision::new("a".repeat(40)).unwrap(),
    }
}

/// Search nodes load shards, so only those declare resident bytes.
fn resident(kind: ArtifactKind) -> u64 {
    u64::from(kind == ArtifactKind::Shard)
}

fn artifact(n: u32, kind: ArtifactKind, partition: Option<Partition>) -> ArtifactReference {
    ArtifactReference::new(
        format!("{n:08x}-2222-4333-8444-555555555555")
            .parse()
            .unwrap(),
        content(),
        kind,
        ArtifactFormatVersion::new(1).unwrap(),
        partition,
        [42; 32],
        100,
        StorageLocation::new(
            "local".into(),
            StorageKey::new(format!("builds/{n}.corfedo")).unwrap(),
        )
        .unwrap(),
        resident(kind),
    )
    .unwrap()
}

/// A manifest with the credentials dataset every build has.
fn manifest(
    content: ContentIdentity,
    mut artifacts: Vec<ArtifactReference>,
    dependencies: DatasetStatus,
) -> Result<BuildManifest, ModelError> {
    let mut credentials = artifact(9, ArtifactKind::Credentials, None);
    if credentials.content() != &content {
        credentials = ArtifactReference::new(
            credentials.id(),
            content.clone(),
            ArtifactKind::Credentials,
            credentials.format(),
            None,
            *credentials.sha256(),
            credentials.size_bytes(),
            credentials.location().clone(),
            credentials.resident_bytes(),
        )?;
    }
    artifacts.push(credentials);
    BuildManifest::new(
        content,
        0,
        artifacts,
        dependencies,
        DatasetStatus::Empty,
        vec![],
        1,
    )
}

#[test]
fn manifest_requires_complete_consistent_partitions() {
    let a = artifact(1, ArtifactKind::Shard, Some(Partition::new(0, 2).unwrap()));
    let b = artifact(2, ArtifactKind::Shard, Some(Partition::new(1, 2).unwrap()));
    assert!(manifest(content(), vec![a.clone()], DatasetStatus::Disabled).is_err());
    assert!(
        manifest(
            content(),
            vec![a.clone(), a.clone()],
            DatasetStatus::Disabled
        )
        .is_err()
    );
    assert!(manifest(content(), vec![a, b], DatasetStatus::Disabled).is_ok());
    assert!(manifest(content(), vec![], DatasetStatus::Disabled).is_err());
}

#[test]
fn enabled_empty_datasets_need_an_artifact() {
    let shard = artifact(1, ArtifactKind::Shard, Some(Partition::new(0, 1).unwrap()));
    let deps = artifact(2, ArtifactKind::Dependencies, None);
    assert!(manifest(content(), vec![shard.clone()], DatasetStatus::Empty).is_err());
    assert!(
        manifest(
            content(),
            vec![shard.clone(), deps.clone()],
            DatasetStatus::Empty
        )
        .is_ok()
    );
    assert!(manifest(content(), vec![shard, deps], DatasetStatus::Disabled).is_err());
}

#[test]
fn wrong_content_and_mutable_location_aliases_are_rejected() {
    let a = artifact(1, ArtifactKind::Shard, Some(Partition::new(0, 1).unwrap()));
    let mut wrong = content();
    wrong.repository_id = RepositoryId::new(43).unwrap();
    assert!(manifest(wrong, vec![a], DatasetStatus::Disabled).is_err());
    let shard = artifact(1, ArtifactKind::Shard, Some(Partition::new(0, 1).unwrap()));
    let deps = ArtifactReference::new(
        "00000002-2222-4333-8444-555555555555".parse().unwrap(),
        content(),
        ArtifactKind::Dependencies,
        ArtifactFormatVersion::new(1).unwrap(),
        None,
        [1; 32],
        100,
        shard.location().clone(),
        0,
    )
    .unwrap();
    assert!(manifest(content(), vec![shard, deps], DatasetStatus::Complete).is_err());
    assert!(
        StorageLocation::new(
            "https://host".into(),
            StorageKey::new("key".into()).unwrap()
        )
        .is_err()
    );
}

#[test]
fn every_manifest_has_the_credentials_dataset() {
    let shard = artifact(1, ArtifactKind::Shard, Some(Partition::new(0, 1).unwrap()));
    let credentials = artifact(2, ArtifactKind::Credentials, None);
    let build = |artifacts: Vec<ArtifactReference>, state| {
        BuildManifest::new(
            content(),
            0,
            artifacts,
            DatasetStatus::Disabled,
            state,
            vec![],
            1,
        )
    };
    assert!(build(vec![shard.clone()], DatasetStatus::Disabled).is_err());
    assert!(build(vec![shard.clone()], DatasetStatus::Empty).is_err());
    assert!(
        build(
            vec![shard.clone(), credentials.clone()],
            DatasetStatus::Empty
        )
        .is_ok()
    );
    assert!(build(vec![shard, credentials], DatasetStatus::Complete).is_ok());
}

#[test]
fn empty_scope_denies_and_tenant_is_part_of_authority() {
    let c = content();
    assert!(!ReadScope::new(c.tenant_id, []).contains(&c));
    assert!(ReadScope::new(c.tenant_id, [c.repository_id]).contains(&c));
    assert!(
        !ReadScope::new(
            "31111111-2222-4333-8444-555555555555".parse().unwrap(),
            [c.repository_id]
        )
        .contains(&c)
    );
}
