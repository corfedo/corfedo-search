//! A module index rebuild that fails leaves the index in service and is retried; a first index whose
//! rebuild failed for good is not pending for the node's first loads, and one that is retried is.
use super::super::test_support::*;
use super::super::*;
use super::*;

#[tokio::test]
async fn a_failed_rebuild_keeps_the_index_in_service_and_is_retried() {
    let root = tempfile::tempdir().unwrap();
    let local =
        Arc::new(corfedo_storage::LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 441, &[("src/a.rs", "pub fn alpha() {}")], 4096);
    upload(local.as_ref(), &output).await;
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([(
            "local".into(),
            local as Arc<dyn corfedo_storage::ArtifactStorage>,
        )]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    node.reconcile(snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    ready(&node).await;
    let tenant: TenantId = TENANT.parse().unwrap();
    let before = indexed(&node, &[build_pin(&output)]).await;
    // A rebuild's attempt fails with an error the node retries.
    let key = Key::Modules(tenant);
    let attempt = {
        let mut s = node.state.lock().unwrap();
        let task = s.tasks.get_mut(&key).unwrap();
        assert_eq!(task.state, LoadState::Installed);
        task.state = LoadState::Running;
        task.attempts = 1;
        task.clone()
    };
    tokio::task::spawn_blocking({
        let node = node.clone();
        move || node.finish(vec![(attempt, Err(anyhow::anyhow!(LoadFailure::Internal)))])
    })
    .await
    .unwrap()
    .unwrap();
    assert!(Arc::ptr_eq(&node.module_index(tenant).unwrap(), &before));
    // The retry builds an index of the same build and puts it in service.
    let mut changed = node.subscribe();
    while node
        .module_index(tenant)
        .is_some_and(|index| Arc::ptr_eq(&index, &before))
    {
        tokio::time::timeout(Duration::from_secs(10), changed.changed())
            .await
            .unwrap()
            .unwrap();
    }
    let after = node.module_index(tenant).unwrap();
    assert_eq!(after.snapshot().builds(), [build_pin(&output)]);
    let task = node.state.lock().unwrap().tasks[&key].clone();
    assert_eq!(
        (task.state, task.attempts, task.failure),
        (LoadState::Installed, 2, None)
    );
    assert!(
        node.readiness()
            .artifacts
            .iter()
            .all(|a| a.state == p::PlacementState::Ready as i32 && a.diagnostics.is_empty())
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_first_loads_have_ended_once_the_first_module_index_is_not_pending() {
    let root = tempfile::tempdir().unwrap();
    let local =
        Arc::new(corfedo_storage::LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(
        root.path(),
        442,
        &[("a.rs", "pub fn alpha() {}"), ("b.rs", "pub fn beta() {}")],
        300,
    );
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([(
            "local".into(),
            local as Arc<dyn corfedo_storage::ArtifactStorage>,
        )]),
    )
    .unwrap();
    // No scheduler runs: each load keeps the state it is given here.
    node.reconcile(snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let loading = |node: &Node| {
        let (report, ended) = node.readiness_sample();
        assert_eq!(report.artifacts.len(), 2);
        assert!(
            report
                .artifacts
                .iter()
                .all(|a| a.state == p::PlacementState::Loading as i32),
            "{report:?}"
        );
        !ended
    };
    assert!(loading(&node), "the shard loads are queued");
    let set = |key: Option<Key>, state: LoadState| {
        let mut s = node.state.lock().unwrap();
        for task in s.tasks.values_mut() {
            if key.as_ref().is_none_or(|key| *key == task.key) {
                task.state = state;
            }
        }
    };
    let modules = Key::Modules(TENANT.parse().unwrap());
    set(None, LoadState::Installed);
    set(Some(modules.clone()), LoadState::Queued);
    assert!(loading(&node), "the first module index is queued");
    set(Some(modules.clone()), LoadState::Retrying);
    assert!(loading(&node), "the first module index is retried");
    set(Some(modules), LoadState::Failed);
    assert!(!loading(&node), "the first module index failed for good");
}

#[tokio::test]
async fn the_first_loads_have_not_ended_while_a_failed_first_module_index_is_retried() {
    let root = tempfile::tempdir().unwrap();
    let local =
        Arc::new(corfedo_storage::LocalFs::new("local", &root.path().join("objects")).unwrap());
    let output = build(root.path(), 443, &[("a.rs", "pub fn alpha() {}")], 4096);
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([(
            "local".into(),
            local as Arc<dyn corfedo_storage::ArtifactStorage>,
        )]),
    )
    .unwrap();
    // No scheduler runs: each load keeps the state it is given here.
    node.reconcile(snapshot(&node.identity, 1, Some(&output)))
        .await
        .unwrap();
    let key = Key::Modules(TENANT.parse().unwrap());
    // The tenant's one shard is loaded, and the given attempt of its first module index fails with an error
    // the node retries.
    let fail = async |attempts| {
        let attempt = {
            let mut s = node.state.lock().unwrap();
            for task in s.tasks.values_mut() {
                task.state = LoadState::Installed;
            }
            let task = s.tasks.get_mut(&key).unwrap();
            task.state = LoadState::Running;
            task.attempts = attempts;
            task.clone()
        };
        let node = node.clone();
        tokio::task::spawn_blocking(move || {
            node.finish(vec![(attempt, Err(anyhow::anyhow!(LoadFailure::Internal)))])
        })
        .await
        .unwrap()
        .unwrap();
    };
    // The module index task's state, and whether the first loads have ended; the tenant's only placement, a
    // partition 0, reports the rebuild's failure.
    let sample = || {
        let (report, ended) = node.readiness_sample();
        let states: Vec<_> = report.artifacts.iter().map(|a| a.state).collect();
        assert_eq!(states, [p::PlacementState::Failed as i32], "{report:?}");
        (node.state.lock().unwrap().tasks[&key].state, ended)
    };
    fail(1).await;
    assert_eq!(sample(), (LoadState::Retrying, false));
    fail(3).await;
    assert_eq!(sample(), (LoadState::Failed, true));
}
