#[path = "../../../tests/runtime/serving.rs"]
mod serving;
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::Indexer;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, sync::Arc};
use support::*;
use tokio_util::sync::CancellationToken;
#[tokio::test]
async fn claimed_exact_build_to_manifest_assignments_and_all_serving_operations() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, platform_stop, platform_task) = FakePlatform::spawn().await;
    let (url, exact, _) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint.clone();
    fake.assignments
        .lock()
        .unwrap()
        .push_back(assignment(url, &exact, 51));
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let stores = BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        stores.clone(),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let result = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    indexer.drain();
    task.await.unwrap().unwrap();
    let Event::Complete(result) = result else {
        unreachable!()
    };
    let Some(p::complete_build_request::Outcome::Manifest(reference)) = result.outcome else {
        panic!("success manifest")
    };
    let reference: ArtifactReference = (&reference).try_into().unwrap();
    let manifest_path = root.path().join("manifest.corfedo");
    local.download(&reference, &manifest_path).await.unwrap();
    let manifest: BuildManifest =
        corfedo_shard::decode_dataset(&std::fs::read(manifest_path).unwrap(), &reference).unwrap();
    assert_eq!(manifest.content().revision.as_str(), exact);
    assert_eq!(manifest.committed_at(), FIXTURE_COMMITTED_AT);
    assert_eq!(manifest.dependencies(), DatasetStatus::Empty);
    let node_root = root.path().join("node");
    std::fs::create_dir(&node_root).unwrap();
    let mut config = node_config(&node_root);
    config.common.platform_endpoint = endpoint;
    // A node ID of its own, so the fixture tells the search node's registration from the indexer's.
    config.common.identity = support::tls()
        .issue(
            "search-fixture",
            &support::tls::engine_id("search", "corfedo-search-fixture"),
        )
        .config();
    let credentials = support::search_credentials(&config);
    let platform = corfedo_runtime::Platform::connect(&config.common, credentials.clone()).unwrap();
    let node = corfedo_host::search::Node::open(config, stores).unwrap();
    let desired = p::AssignmentSnapshot {
        node: Some((&node.identity).into()),
        snapshot_revision: 1,
        search: manifest
            .artifacts()
            .iter()
            .filter(|a| a.kind() == ArtifactKind::Shard)
            .map(|a| p::SearchPlacement {
                artifact: Some(a.into()),
                assignment_revision: 1,
            })
            .collect(),
    };
    fake.publish(desired).await;
    let stop = CancellationToken::new();
    let control = tokio::spawn(corfedo_host::search::control::run(
        node.clone(),
        platform,
        stop.clone(),
        std::future::ready(()),
    ));
    event(&mut events, |e| {
        matches!(
            e,
            Event::Ready(r) if !r.artifacts.is_empty()
                && r.artifacts.iter().all(|a| a.state == p::PlacementState::Ready as i32)
        )
    })
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("https://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(corfedo_host::search::server::serve(
        corfedo_host::search::server::Services { node },
        listener,
        credentials,
        stop.clone(),
    ));
    serving::exercise(
        endpoint,
        support::tls().client(),
        TENANT,
        (&corfedo_model::BuildPin::from(manifest.content())).into(),
    )
    .await;
    stop.cancel();
    control.await.unwrap().unwrap();
    server.await.unwrap().unwrap();
    platform_stop.cancel();
    platform_task.await.unwrap();
}
