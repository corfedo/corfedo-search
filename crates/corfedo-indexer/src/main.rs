//! Local artifact builder with canonical input identities.
use corfedo_indexer::*;
use corfedo_model::*;
use sha2::Digest;
fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "verify" {
        // Admission against the file's own checksum and identity, then the semantic checker.
        let path = std::path::Path::new(&args[2]);
        let bytes = std::fs::read(path)?;
        let (header, _) = corfedo_shard::decode_sections(&bytes)?;
        let reference = ArtifactReference::new(
            header.artifact_id,
            header.content,
            header.kind,
            ArtifactFormatVersion::new(corfedo_shard::FORMAT_VERSION)?,
            header.partition,
            sha2::Sha256::digest(&bytes).into(),
            bytes.len() as u64,
            StorageLocation::new("local".into(), StorageKey::new("artifact".into())?)?,
            resident_bytes(header.kind, &bytes)?,
        )?;
        let reader = corfedo_shard::ShardReader::admit(path, &reference)?;
        corfedo_discovery::index::ModuleRecords::from_shard(&reader)?;
        corfedo_shard::verify_artifact_semantics(&bytes)?;
        println!("artifact admitted and semantics verified");
        return Ok(());
    }
    anyhow::ensure!(
        args.len() == 11,
        "usage: corfedo-index ROOT OUTPUT TENANT_UUID REPOSITORY_ID BUILD_UUID ATTEMPT EXACT_REVISION COMMITTED_AT BACKEND REPOSITORY_NAME"
    );
    let content = ContentIdentity {
        tenant_id: args[3].parse()?,
        repository_id: RepositoryId::new(args[4].parse()?)?,
        build: BuildAttemptIdentity {
            build_id: args[5].parse()?,
            attempt: BuildAttemptNumber::new(args[6].parse()?)?,
        },
        revision: SourceRevision::new(args[7].clone())?,
    };
    let options = BuildOptions {
        content,
        committed_at: args[8].parse()?,
        output: args[2].clone().into(),
        backend: args[9].clone(),
        key_prefix: StorageKey::new("artifacts".into())?,
        // Only the checkout's Git directory is left out; the platform sends the policy of a real build.
        exclusions: ExclusionPolicy {
            base_excludes: vec!["**/.git/**".into()],
            ..Default::default()
        },
        partition_bytes: 8 * 1024 * 1024,
        repository_name: args[10].clone(),
        evidence_budget: Default::default(),
        dependencies: true,
        // Masked, as by default for workspaces. The zero key makes local fingerprints comparable only within local
        // output.
        credentials: credentials::CredentialPolicy {
            mask: true,
            fingerprint_key: credentials::FingerprintKey::new([0; 32]),
        },
    };
    let output = build(
        std::path::Path::new(&args[1]),
        &options,
        &Cancellation::default(),
        |p| {
            eprintln!(
                "{:?}: {}/{} files, {} bytes, {} artifacts",
                p.phase, p.files_read, p.files_total, p.bytes_read, p.artifacts_encoded
            )
        },
    )?;
    println!("{}", output.manifest_path.display());
    Ok(())
}
