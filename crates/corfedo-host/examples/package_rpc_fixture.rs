#[path = "../../../tests/runtime/mod.rs"]
mod support;

use anyhow::{Context, Result, ensure};
use corfedo_host::search::{
    Node,
    server::{Services, serve},
};
use corfedo_model::ArtifactKind;
use corfedo_storage::{ArtifactStorage, LocalFs};
use serde::Serialize;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use support::*;
use tokio_util::sync::CancellationToken;

const FILES: [(&str, &str); 3] = [
    (
        "src/alpha.rs",
        "pub fn package_alpha() { let searchable = 1; }\n",
    ),
    (
        "src/beta.rs",
        "pub fn package_beta() { let searchable = 2; }\n",
    ),
    (
        "src/gamma.rs",
        "pub fn package_gamma() { let searchable = 3; }\n",
    ),
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Fixture<'a> {
    endpoint: String,
    /// PEM CA that issued the server certificate.
    ca: String,
    /// The Gateway identity a caller presents; the node accepts only its SPIFFE ID.
    certificate: String,
    key: String,
    tenant: &'a str,
    repository_id: u64,
    files: BTreeMap<&'a str, &'a str>,
    shards: usize,
    build_id: String,
    attempt: u32,
}

#[tokio::main]
async fn main() -> Result<()> {
    let readiness_path = PathBuf::from(
        std::env::args()
            .nth(1)
            .context("usage: package_rpc_fixture READINESS_JSON")?,
    );
    ensure!(
        std::env::args().len() == 2,
        "usage: package_rpc_fixture READINESS_JSON"
    );
    let root = tempfile::tempdir()?;
    let config = node_config(root.path());
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects"))?);
    let output = build(root.path(), 91, &FILES, 700);
    let shards = output
        .artifacts
        .iter()
        .filter(|(a, _)| a.kind() == ArtifactKind::Shard)
        .count();
    ensure!(shards > 1, "fixture must cover multiple shards");
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )?;
    let stop = CancellationToken::new();
    let mut scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let result = async {
        node.reconcile(snapshot(&node.identity, 1, Some(&output)))
            .await?;
        tokio::time::timeout(Duration::from_secs(35), ready(&node))
            .await
            .context("node readiness timeout")?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("https://{}", listener.local_addr()?);
        let tls = support::tls();
        let mut server = tokio::spawn(serve(
            Services { node },
            listener,
            support::search_identity(),
            stop.clone(),
        ));
        let fixture = Fixture {
            endpoint,
            ca: tls.ca.display().to_string(),
            certificate: tls.gateway.certificate.display().to_string(),
            key: tls.gateway.key.display().to_string(),
            tenant: TENANT,
            repository_id: 42,
            files: FILES.into_iter().collect(),
            shards,
            build_id: uuid::Uuid::from_u128(91).to_string(),
            attempt: 1,
        };
        let pending_path = readiness_path.with_extension("json.pending");
        std::fs::write(&pending_path, serde_json::to_vec(&fixture)?)?;
        std::fs::rename(&pending_path, &readiness_path)?;
        // The parent process owns stdin and closes it after the consumer exits.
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
            .context("server shutdown timeout")???;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), &mut scheduler)
        .await
        .context("scheduler shutdown timeout")???;
    result
}
