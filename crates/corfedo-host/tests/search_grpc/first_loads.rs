//! Searches of a tenant whose first loads have not ended, so that the node serves no module index
//! of it, while a build of it is already searchable.
use crate::node::*;
use crate::support::{self, *};
use corfedo_host::search::Node;
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Without a module index in service, a search without a supplied ranking reads an index without
/// builds: one whose query has a module text answers `missing_builds`, as both rounds do, and one
/// without a module text returns its page. A search with a supplied ranking returns its page.
/// Once the first loads end, the search ranks with the tenant's index.
#[tokio::test(flavor = "multi_thread")]
async fn a_search_ranks_no_build_before_the_tenants_first_loads_end() {
    let root = tempfile::tempdir().unwrap();
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let mut shards = vec![];
    for repository in [42u64, 43] {
        let name = format!("acme/repository-{repository}");
        let section = module_section(repository, &name, &["src"]);
        let build = repository.into();
        shards.push(module_shard(root.path(), &local, repository, build, &section, None).await);
    }
    let (store, mut entered) = GateStorage::new(local.clone(), None);
    store.downloads.store(true, Ordering::SeqCst);
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), store.clone() as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let tenant: TenantId = TENANT.parse().unwrap();
    assign(
        &node,
        placed(&node.identity, 1, &[(&shards[0], 1), (&shards[1], 1)]),
    )
    .await
    .unwrap();
    // One build is installed while the other still downloads.
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(10), entered.recv())
            .await
            .unwrap()
            .unwrap();
    }
    store.gate.add_permits(1);
    let active = || {
        let snapshot = node.search().registry().snapshot(tenant);
        (shards.iter())
            .map(|shard| BuildPin::from(shard.content()))
            .find(|pin| snapshot.active_build(pin).is_some())
    };
    until(&node, || active().is_some()).await;
    let pin = active().unwrap();
    assert!(node.module_index(tenant).is_none());
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let client = p::engine_query_client::EngineQueryClient::new(channel);
    let mut request = search();
    request.scope.as_mut().unwrap().repository_ids = vec![pin.repository_id.get()];
    request.builds = Some(std::slice::from_ref(&pin).into());
    request.query = Some(text("repository build"));
    let searched = |request: p::SearchRequest| {
        let client = client.clone();
        async move {
            client
                .clone()
                .search(support::request(request, Duration::from_secs(10)))
                .await
                .unwrap()
                .into_inner()
                .result
        }
    };
    // A module text, no supplied ranking: the rounds and the search answer alike.
    let result = searched(request.clone()).await;
    assert!(
        matches!(result, Some(p::search_response::Result::MissingBuilds(_))),
        "{result:?}"
    );
    let statistics = client
        .clone()
        .module_statistics(support::request(
            statistics_request(&request),
            Duration::from_secs(10),
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(
        matches!(
            statistics.result,
            Some(p::module_statistics_response::Result::MissingBuilds(_))
        ),
        "{statistics:?}"
    );
    let page = |result: Option<p::search_response::Result>| match result {
        Some(p::search_response::Result::Page(page)) => page,
        other => panic!("search page: {other:?}"),
    };
    // No module text: the search takes the tenant's module index, none yet, but does not consult
    // it, ranks nothing and answers.
    let mut all = request.clone();
    all.query = search().query;
    let unranked = page(searched(all).await);
    assert_eq!(unranked.results.len(), 1);
    assert_eq!(unranked.module_ranking, p::ModuleRankingSource::Node as i32);
    // A supplied ranking.
    let mut supplied = request.clone();
    supplied.module_ranking = Some(p::ModuleRanking {
        modules: vec![p::ModuleRank {
            repository_id: pin.repository_id.get(),
            directory: "src".into(),
            rank: 0,
        }],
    });
    let ranked = page(searched(supplied).await);
    assert_eq!(ranked.results.len(), 1);
    assert_eq!(
        ranked.module_ranking,
        p::ModuleRankingSource::Supplied as i32
    );
    // The first loads end: the search ranks with the tenant's index.
    store.gate.add_permits(1);
    ready(&node).await;
    assert!(node.module_index(tenant).is_some());
    let own = page(searched(request).await);
    assert_eq!(own.results.len(), 1);
    assert_eq!(own.module_ranking, p::ModuleRankingSource::Node as i32);
    stop.cancel();
    server.await.unwrap().unwrap();
    scheduler.await.unwrap().unwrap();
}
