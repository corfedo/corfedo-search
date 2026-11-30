//! Canonical search fixtures use real shard encoding, node loading and mutually authenticated RPCs.
#[path = "../../../tests/runtime/mod.rs"]
mod support;

use anyhow::{Context, Result, ensure};
use corfedo_host::search::{
    Node,
    server::{Services, serve},
};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_shard::{ArtifactHeader, FileInput, encode_shard, write_artifact};
use corfedo_storage::{ArtifactStorage, LocalFs};
use prost::Message;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
struct CorpusFile {
    repository: u64,
    path: String,
    content: String,
}

fn build(args: &[String]) -> Result<()> {
    ensure!(
        args.len() == 6,
        "build ASSIGNMENT.pb CORPUS.json REPOSITORY INCOMING OUTPUT.pb"
    );
    let assignment = p::BuildAssignment::decode(std::fs::read(&args[1])?.as_slice())?;
    let content: ContentIdentity = assignment.content.as_ref().context("content")?.try_into()?;
    let repository: u64 = args[3].parse()?;
    ensure!(
        (1..=4).contains(&repository),
        "canonical repository 1..4 required"
    );
    let corpus: Vec<CorpusFile> = serde_json::from_slice(&std::fs::read(&args[2])?)?;
    let files: Vec<_> = corpus
        .into_iter()
        .filter(|f| f.repository == repository)
        .collect();
    let count = if files.len() > 1 { 2 } else { 1 };
    let mut snapshot = p::AssignmentSnapshot::default();
    for ordinal in 0..count {
        let id: ArtifactId = uuid::Uuid::new_v4().to_string().parse()?;
        let partition = Partition::new(ordinal, count)?;
        let inputs = files
            .iter()
            .enumerate()
            .filter(|(i, _)| *i % count as usize == ordinal as usize)
            .map(|(_, f)| {
                Ok(FileInput {
                    path: RepositoryPath::new(f.path.clone())?,
                    language: if f.path.ends_with(".cs") {
                        "csharp"
                    } else {
                        "text"
                    }
                    .into(),
                    content: f.content.as_bytes().to_vec(),
                    symbols: vec![],
                    class: Default::default(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let bytes = encode_shard(
            &ArtifactHeader {
                content: content.clone(),
                artifact_id: id,
                kind: ArtifactKind::Shard,
                partition: Some(partition),
            },
            inputs,
            if ordinal == 0 {
                format!(
                    r#"{{"repository_name":{},"modules":[]}}"#,
                    serde_json::to_string(&assignment.repository_name)?
                )
                .into_bytes()
            } else {
                vec![]
            },
        )?;
        let key = StorageKey::new(format!("{}/{}.corfedo", assignment.output_key_prefix, id))?;
        write_artifact(&Path::new(&args[4]).join(key.as_str()), &bytes)?;
        let reference = ArtifactReference::new(
            id,
            content.clone(),
            ArtifactKind::Shard,
            ArtifactFormatVersion::new(1)?,
            Some(partition),
            Sha256::digest(&bytes).into(),
            bytes.len() as u64,
            StorageLocation::new(assignment.output_backend.clone(), key)?,
            corfedo_shard::shard_resident_bytes(&bytes)?,
        )?;
        snapshot.search.push(p::SearchPlacement {
            artifact: Some((&reference).into()),
            assignment_revision: 1,
        });
    }
    std::fs::write(&args[5], snapshot.encode_to_vec())?;
    Ok(())
}

async fn run(args: &[String]) -> Result<()> {
    ensure!(args.len() == 4, "serve ACCEPTED SNAPSHOT.pb READINESS.json");
    let root = tempfile::tempdir()?;
    let config = support::node_config(root.path());
    let mut snapshot = p::AssignmentSnapshot::decode(std::fs::read(&args[2])?.as_slice())?;
    let backend = snapshot
        .search
        .first()
        .context("search assignments")?
        .artifact
        .as_ref()
        .context("artifact")?
        .location
        .as_ref()
        .context("location")?
        .backend
        .clone();
    let local = Arc::new(LocalFs::new(&backend, Path::new(&args[1]))?);
    let node = Node::open(
        config,
        BTreeMap::from([(backend, local as Arc<dyn ArtifactStorage>)]),
    )?;
    snapshot.node = Some((&node.identity).into());
    snapshot.snapshot_revision = 1;
    let stop = CancellationToken::new();
    let mut scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let result = async {
        node.reconcile(snapshot).await?;
        tokio::time::timeout(Duration::from_secs(35), support::ready(&node))
            .await
            .context("readiness timeout")?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("https://{}", listener.local_addr()?);
        let tls = support::tls();
        let mut server = tokio::spawn(serve(
            Services { node },
            listener,
            support::search_identity(),
            stop.clone(),
        ));
        let readiness = PathBuf::from(&args[3]);
        let pending = readiness.with_extension("pending");
        std::fs::write(
            &pending,
            serde_json::to_vec(&serde_json::json!({ "endpoint": endpoint, "ca": tls.ca,
                    "certificate": tls.gateway.certificate, "key": tls.gateway.key }))?,
        )?;
        std::fs::rename(pending, readiness)?;
        tokio::task::spawn_blocking(|| {
            use std::io::Read;
            let mut input = std::io::stdin();
            let mut byte = [0];
            while input.read(&mut byte).unwrap_or(0) != 0 {}
        })
        .await?;
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), &mut server)
            .await
            .context("RPC shutdown timeout")???;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), &mut scheduler)
        .await
        .context("scheduler shutdown timeout")???;
    result
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("build") => build(&args),
        Some("serve") => run(&args).await,
        _ => anyhow::bail!("expected build or serve"),
    }
}
