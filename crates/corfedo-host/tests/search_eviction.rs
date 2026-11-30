#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::{Node, server::Services};
use corfedo_model::*;
use corfedo_protocol::engine::{self as p, engine_query_server::EngineQuery};
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

struct SyncGate {
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    failed: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SyncGate {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().name() == "corfedo_cache_eviction_retry"
            && let Some(sender) = self.failed.lock().unwrap().take()
        {
            let _ = sender.send(());
        }
        if event.metadata().name() == "corfedo_cache_eviction_sync"
            && let Some(sender) = self.entered.lock().unwrap().take()
        {
            let _ = sender.send(());
            // A failed assertion must not strand the runtime's blocking thread.
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_eviction_preserves_search_reassignment_accounting_and_old_readers() {
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (failed, retrying) = tokio::sync::oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(SyncGate {
        entered: Mutex::new(Some(entered)),
        failed: Mutex::new(Some(failed)),
        release: Mutex::new(held),
    }))
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let primary = build(
        root.path(),
        601,
        &[("primary.rs", "pub fn stable_primary() {}")],
        4096,
    );
    let source = root.path().join("churn-source");
    std::fs::create_dir(&source).unwrap();
    for n in 0..65 {
        std::fs::write(source.join(format!("f{n}.rs")), "pub fn retired() {}\n").unwrap();
    }
    let mut identity = content(602, &"b".repeat(40));
    identity.repository_id = RepositoryId::new(43).unwrap();
    let churn = corfedo_indexer::build(
        &source,
        &corfedo_indexer::BuildOptions {
            content: identity,
            committed_at: 1_760_967_125,
            output: root.path().join("churn-output"),
            backend: "local".into(),
            key_prefix: StorageKey::new("churn".into()).unwrap(),
            exclusions: corfedo_indexer::ExclusionPolicy {
                max_file_bytes: 300,
                ..Default::default()
            },
            partition_bytes: 300,
            repository_name: "acme/churn".into(),
            evidence_budget: Default::default(),
            dependencies: false,
            credentials: corfedo_indexer::credentials::CredentialPolicy {
                mask: true,
                fingerprint_key: corfedo_indexer::credentials::FingerprintKey::new([7; 32]),
            },
        },
        &Default::default(),
        |_| {},
    )
    .unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    upload(local.as_ref(), &primary).await;
    upload(local.as_ref(), &churn).await;
    let node = Node::open(
        config.clone(),
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let mut both = snapshot(&node.identity, 1, Some(&primary));
    both.search
        .extend(snapshot(&node.identity, 1, Some(&churn)).search);
    assert!(both.search.len() > 33);
    node.reconcile(both.clone()).await.unwrap();
    ready(&node).await;
    let old = node.search().registry().snapshot(TENANT.parse().unwrap());
    let bytes = node.activity().2;
    let cache =
        corfedo_host::search::cache::Cache::open(config.common.data_dir.join("cache")).unwrap();
    let old_files: Vec<_> = std::fs::read_dir(cache.root())
        .unwrap()
        .map(|p| p.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "corfedo"))
        .collect();
    let mut primary_only = snapshot(&node.identity, 2, Some(&primary));
    primary_only
        .search
        .iter_mut()
        .for_each(|p| p.assignment_revision = 1);
    node.reconcile(primary_only).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), reached)
        .await
        .unwrap()
        .unwrap();
    let services = Services { node: node.clone() };
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        services.search(support::request(
            p::SearchRequest {
                builds: Some(
                    std::slice::from_ref(&corfedo_model::BuildPin::from(
                        old.active().map(|(_, shards)| shards).next().unwrap()[0]
                            .reference()
                            .content(),
                    ))
                    .into(),
                ),
                scope: Some(p::ReadScope {
                    tenant_id: uuid::Uuid::parse_str(TENANT).unwrap().as_bytes().to_vec(),
                    repository_ids: vec![42],
                }),
                query: Some(p::SearchAst {
                    node: Some(p::search_ast::Node::MatchAll(p::MatchAllNode {})),
                }),
                options: Some(p::SearchOptions {
                    result_type: None,
                    max_ranges_per_hit: None,
                    page_size: 10,
                    snippet_bytes: 128,
                    max_file_bytes: 4096,
                }),
                budget: Some(p::ExecutionBudget {
                    deadline_ms: 2000,
                    max_work_units: 1024 * 1024,
                }),
                ..Default::default()
            },
            Duration::from_secs(2),
        )),
    )
    .await
    .expect("eviction blocked unrelated search")
    .unwrap()
    .into_inner();
    let Some(p::search_response::Result::Page(page)) = response.result else {
        panic!("page")
    };
    assert!(page.next.is_empty());
    assert_eq!(page.results.len(), 1);
    assert_eq!(
        node.activity().2,
        bytes,
        "detached bytes stay charged until sync"
    );
    let metadata_removed = old_files
        .iter()
        .filter(|p| !p.with_extension("corfedo.json").exists())
        .count();
    assert_eq!(metadata_removed, 32, "one bounded batch before its sync");
    assert!(
        old_files.iter().all(|p| p.exists()),
        "data retained until metadata sync"
    );
    // Fail one unlink after metadata sync, then restore it for scheduler retry.
    let blocked = old_files
        .iter()
        .find(|p| !p.with_extension("corfedo.json").exists())
        .unwrap();
    let saved = root.path().join("blocked-generation");
    std::fs::rename(blocked, &saved).unwrap();
    std::fs::create_dir(blocked).unwrap();
    both.snapshot_revision = 3;
    both.search
        .iter_mut()
        .filter(|p| {
            p.artifact
                .as_ref()
                .unwrap()
                .content
                .as_ref()
                .unwrap()
                .repository_id
                == 43
        })
        .for_each(|p| p.assignment_revision = 3);
    tokio::time::timeout(Duration::from_secs(2), node.reconcile(both))
        .await
        .expect("eviction blocked reassignment")
        .unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), retrying)
        .await
        .unwrap()
        .unwrap();
    assert!(node.activity().2 >= bytes, "failed cleanup remains charged");
    std::fs::remove_dir(blocked).unwrap();
    std::fs::rename(saved, blocked).unwrap();
    ready(&node).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while node.activity().2 != bytes {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(node.activity().2, bytes);
    assert_eq!(old.numeric_totals().0, 66);
    for shard in old.active().flat_map(|(_, shards)| shards) {
        assert!(!shard.reader.file(0).content().is_empty());
    }
    // The detached generations are gone; current desired copies survive cleanup.
    assert_eq!(old_files.iter().filter(|p| !p.exists()).count(), 32);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(node.activity().2, bytes);
    assert!(
        node.readiness()
            .artifacts
            .iter()
            .all(|p| p.state == p::PlacementState::Ready as i32)
    );
    drop(old);
    node.reconcile(snapshot(&node.identity, 4, None))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while node.activity().2 != 0 || node.memory_usage().used != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(std::fs::read_dir(cache.root()).unwrap().count(), 0);
}
