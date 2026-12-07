use crate::support::{self, *};
use corfedo_host::search::{
    Node,
    server::{Services, serve},
};
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub(crate) fn model_pin() -> corfedo_model::BuildPin {
    corfedo_model::BuildPin::from(&support::content(41, &"a".repeat(40)))
}

pub(crate) fn pin() -> p::BuildPin {
    (&model_pin()).into()
}

pub(crate) fn search() -> p::SearchRequest {
    p::SearchRequest {
        builds: Some(std::slice::from_ref(&model_pin()).into()),
        scope: Some(p::ReadScope {
            tenant_id: uuid::Uuid::parse_str(TENANT).unwrap().as_bytes().to_vec(),
            repository_ids: vec![42],
        }),
        query: Some(p::SearchAst {
            node: Some(p::search_ast::Node::MatchAll(p::MatchAllNode {})),
        }),
        options: Some(p::SearchOptions {
            page_size: 100,
            snippet_bytes: 128,
            max_file_bytes: 1024 * 1024,
            result_type: None,
            max_ranges_per_hit: None,
        }),
        budget: Some(p::ExecutionBudget {
            deadline_ms: 5000,
            max_work_units: 256 * 1024 * 1024,
        }),
        ..Default::default()
    }
}

pub(crate) fn text(text: &str) -> p::SearchAst {
    p::SearchAst {
        node: Some(p::search_ast::Node::Text(p::TextNode { text: text.into() })),
    }
}

/// The statistics round of `search`: its scope, query, budget and pins.
pub(crate) fn statistics_request(search: &p::SearchRequest) -> p::ModuleStatisticsRequest {
    p::ModuleStatisticsRequest {
        scope: search.scope.clone(),
        query: search.query.clone(),
        budget: search.budget,
        builds: search.builds.clone(),
    }
}

/// The rank round of `search` with the parts `statistics`.
pub(crate) fn rank_request(
    search: &p::SearchRequest,
    statistics: Vec<p::ModuleStatisticsPart>,
) -> p::RankModulesRequest {
    p::RankModulesRequest {
        scope: search.scope.clone(),
        query: search.query.clone(),
        budget: search.budget,
        builds: search.builds.clone(),
        statistics,
    }
}

pub(crate) fn tally_request() -> p::TallyRequest {
    let search = search();
    p::TallyRequest {
        scope: search.scope,
        query: Some(p::SearchAst {
            node: Some(p::search_ast::Node::Literal(p::LiteralNode {
                text: "needle".into(),
                field: None,
                case_mode: p::CaseMode::Auto as i32,
            })),
        }),
        max_file_bytes: 1024 * 1024,
        budget: search.budget,
        builds: search.builds,
        after: vec![],
    }
}

/// The engine's tally step for `wire`, run as the node's handler runs it.
pub(crate) fn engine_tally(node: &Node, wire: &p::TallyRequest) -> p::TallyResponse {
    let input = corfedo_search::TallyRequest::try_from(wire).unwrap();
    match node.search().tally_with_workers(
        input,
        corfedo_search::Cancellation::default(),
        Instant::now() + Duration::from_secs(60),
        Some(&node.workers),
    ) {
        Ok(step) => (&step).into(),
        Err(corfedo_search::SearchError::NoProgress(stop)) => (&stop).into(),
        Err(error) => panic!("{error:?}"),
    }
}

/// A step without the node's timing, which differs between calls.
pub(crate) fn untimed(mut response: p::TallyResponse) -> p::TallyResponse {
    match response.result.as_mut() {
        Some(p::tally_response::Result::Step(step)) => {
            let execution = step.execution.as_mut().unwrap();
            assert!(execution.compute_us > 0);
            (execution.queue_us, execution.compute_us) = (0, 0);
        }
        Some(p::tally_response::Result::NoProgress(stop)) => {
            let execution = stop.execution.as_mut().unwrap();
            assert!(execution.compute_us > 0);
            (execution.queue_us, execution.compute_us) = (0, 0);
        }
        _ => {}
    }
    response
}

/// A node with `config` serving `outputs`, its client, the outputs' pins and the node's shutdown,
/// once its superindex is [compacted](compacted).
pub(crate) async fn serving_node(
    root: &std::path::Path,
    config: corfedo_runtime::SearchConfig,
    outputs: &[corfedo_indexer::BuildOutput],
) -> (
    Arc<Node>,
    p::engine_query_client::EngineQueryClient<tonic::transport::Channel>,
    Vec<corfedo_model::BuildPin>,
    impl std::future::Future<Output = ()> + use<>,
) {
    let local = Arc::new(LocalFs::new("local", &root.join("objects")).unwrap());
    for output in outputs {
        upload(local.as_ref(), output).await;
    }
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let mut assignment = snapshot(&node.identity, 1, None);
    for output in outputs {
        assignment
            .search
            .extend(snapshot(&node.identity, 1, Some(output)).search);
    }
    let stop = CancellationToken::new();
    let scheduler = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    assign(&node, assignment).await.unwrap();
    ready(&node).await;
    compacted(&node).await;
    let (server, channel) = serve_and_connect(&node, &stop).await;
    let client = p::engine_query_client::EngineQueryClient::new(channel);
    let pins: Vec<corfedo_model::BuildPin> = outputs
        .iter()
        .map(|output| output.manifest_reference.content().into())
        .collect();
    let shutdown = async move {
        stop.cancel();
        server.await.unwrap().unwrap();
        scheduler.await.unwrap().unwrap();
    };
    (node, client, pins, shutdown)
}

/// Waits until the compactor has merged the tenant's superindex into one segment. Selecting shards
/// costs units by the node's superindex segments, which merge in the background after loads; with
/// one segment and no shard installed or removed the node compacts no more, so the steps of a
/// request that a test compares, over gRPC and on the engine, with and without workers, see the
/// same segments.
pub(crate) async fn compacted(node: &Node) {
    let tenant = TENANT.parse().unwrap();
    let mut changes = node.subscribe();
    while node
        .search()
        .registry()
        .snapshot(tenant)
        .superindex()
        .segment_count()
        > 1
    {
        tokio::time::timeout(Duration::from_secs(30), changes.changed())
            .await
            .expect("compaction watchdog")
            .unwrap();
    }
}

/// Serves `node`'s services on a local port until `stop`: the server's task and the TLS endpoint
/// of a client of them.
pub(crate) async fn serve_node(
    node: &Arc<Node>,
    stop: &CancellationToken,
) -> (
    tokio::task::JoinHandle<anyhow::Result<()>>,
    tonic::transport::Endpoint,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("https://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(serve(
        Services { node: node.clone() },
        listener,
        support::search_identity(),
        stop.clone(),
    ));
    let endpoint = tonic::transport::Endpoint::from_shared(endpoint)
        .unwrap()
        .tls_config(support::tls().client())
        .unwrap();
    (server, endpoint)
}

/// Serves `node`'s services as [`serve_node`] does: the server's task and a channel connected to
/// them.
pub(crate) async fn serve_and_connect(
    node: &Arc<Node>,
    stop: &CancellationToken,
) -> (
    tokio::task::JoinHandle<anyhow::Result<()>>,
    tonic::transport::Channel,
) {
    let (server, endpoint) = serve_node(node, stop).await;
    (server, endpoint.connect().await.unwrap())
}

/// Holds one of `node`'s compute slots from inside it; awaiting the returned future releases the
/// slot and waits for its task to end.
pub(crate) async fn hold_compute_slot(node: &Arc<Node>) -> impl Future<Output = ()> + use<> {
    hold_slot(&node.compute).await
}

/// Holds a slot of `admission` (a node's compute slots or its ranking lane) from inside it;
/// awaiting the returned future releases the slot and waits for its task to end.
pub(crate) async fn hold_slot(
    admission: &corfedo_runtime::Compute,
) -> impl Future<Output = ()> + use<> {
    let release = Arc::new(std::sync::Barrier::new(2));
    let held = release.clone();
    let (entered, running) = tokio::sync::oneshot::channel();
    let admission = admission.clone();
    let holder = tokio::spawn(async move {
        let until = Instant::now() + Duration::from_secs(30);
        admission
            .run(until, until, move |_| {
                entered.send(()).unwrap();
                held.wait();
                Ok(())
            })
            .await
    });
    running.await.unwrap();
    async move {
        tokio::task::spawn_blocking(move || release.wait())
            .await
            .unwrap();
        holder.await.unwrap().unwrap();
    }
}

/// An idle pool with `node`'s worker limits, and the number of workers it granted.
pub(crate) fn counting_pool(
    node: &Node,
) -> (
    corfedo_search::WorkerPool,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let granted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = granted.clone();
    let pool = corfedo_search::WorkerPool::new(
        node.workers.limits(),
        Box::new(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Some(Box::new(()) as Box<dyn Send>)
        }),
    )
    .unwrap();
    (pool, granted)
}
