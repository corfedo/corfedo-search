#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::{
    Indexer,
    cache::{EntryKey, RepositoryCache},
    git::GitCheckout,
};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::RepositoryCacheConfig;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};
use support::*;
use tokio_util::sync::CancellationToken;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn revision(value: &str) -> SourceRevision {
    SourceRevision::new(value.to_owned()).unwrap()
}

fn limits() -> RepositoryCacheConfig {
    RepositoryCacheConfig {
        max_bytes: 1 << 30,
        min_free_disk_bytes: 0,
        max_idle_hours: 24,
    }
}

fn key(repository: u64) -> EntryKey {
    EntryKey {
        tenant: TENANT.parse().unwrap(),
        repository: RepositoryId::new(repository).unwrap(),
    }
}

async fn acquire(work: &Path, entry: &Path, url: &str, rev: &str) -> anyhow::Result<GitCheckout> {
    GitCheckout::acquire_cached(
        work,
        entry,
        url,
        None,
        &revision(rev),
        None,
        Duration::from_secs(10).into(),
        &CancellationToken::new(),
    )
    .await
}

#[tokio::test]
async fn cached_builds_check_out_exact_revisions_and_keep_one_shallow_commit() {
    let root = tempfile::tempdir().unwrap();
    let (url, exact, tip) = git_fixture(root.path());
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let entry = root.path().join("repos/42");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();

    let first = acquire(&work, &entry, &url, &exact).await.unwrap();
    assert!(first.cached());
    assert_eq!(first.committed_at(), FIXTURE_COMMITTED_AT);
    assert!(
        std::fs::read_to_string(first.root().join("lib.rs"))
            .unwrap()
            .contains("exact_revision")
    );
    assert!(!first.root().join(".git").exists());
    first.close().await.unwrap();
    GitCheckout::commit_cached(
        &entry,
        &revision(&exact),
        Duration::from_secs(10).into(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(git(&entry, &["rev-parse", "refs/corfedo/last"]), exact);

    let second = acquire(&work, &entry, &url, &tip).await.unwrap();
    assert!(
        std::fs::read_to_string(second.root().join("lib.rs"))
            .unwrap()
            .contains("moving_tip")
    );
    assert_eq!(second.committed_at(), FIXTURE_COMMITTED_AT + 60);
    second.close().await.unwrap();
    GitCheckout::commit_cached(
        &entry,
        &revision(&tip),
        Duration::from_secs(10).into(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(git(&entry, &["rev-parse", "refs/corfedo/last"]), tip);
    assert_eq!(git(&entry, &["for-each-ref", "refs/corfedo/next"]), "");
    // The previous revision and its shallow root are pruned; the repository's HEAD and config stay untouched.
    assert_eq!(
        std::fs::read_to_string(entry.join("shallow"))
            .unwrap()
            .trim(),
        tip
    );
    assert!(
        std::process::Command::new("git")
            .args(["cat-file", "-e", &exact])
            .current_dir(&entry)
            .status()
            .unwrap()
            .code()
            != Some(0)
    );
    let config = std::fs::read_to_string(entry.join("config")).unwrap();
    assert!(!config.contains("remote") && !config.contains("credential"));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[tokio::test]
async fn cached_revision_still_requires_the_remote() {
    let root = tempfile::tempdir().unwrap();
    let (url, exact, _) = git_fixture(root.path());
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let entry = root.path().join("repos/42");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    acquire(&work, &entry, &url, &exact)
        .await
        .unwrap()
        .close()
        .await
        .unwrap();
    std::fs::rename(root.path().join("git"), root.path().join("gone")).unwrap();
    assert!(acquire(&work, &entry, &url, &exact).await.is_err());
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[tokio::test]
async fn failed_first_fetch_leaves_no_entry() {
    let root = tempfile::tempdir().unwrap();
    let (_, exact, _) = git_fixture(root.path());
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let parent = root.path().join("repos");
    std::fs::create_dir_all(&parent).unwrap();
    assert!(
        acquire(
            &work,
            &parent.join("42"),
            "file:///corfedo-missing-repository",
            &exact
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[tokio::test]
async fn cache_keeps_its_id_and_removes_crash_leftovers() {
    let root = tempfile::tempdir().unwrap();
    let cache_root = root.path().join("repos");
    let id = RepositoryCache::open(cache_root.clone(), limits())
        .unwrap()
        .id();
    let entry = cache_root.join(format!("entries/{TENANT}/42"));
    std::fs::create_dir_all(entry.join("refs")).unwrap();
    std::fs::write(entry.join("refs/next.lock"), b"").unwrap();
    std::fs::write(entry.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let unfinished = cache_root.join(format!("entries/{TENANT}/43.new-0"));
    std::fs::create_dir_all(&unfinished).unwrap();
    let cache = RepositoryCache::open(cache_root.clone(), limits()).unwrap();
    assert_eq!(cache.id(), id);
    assert!(!entry.join("refs/next.lock").exists() && entry.join("HEAD").exists());
    assert!(!unfinished.exists());
    assert!(cache.bytes() > 0);
    std::fs::remove_dir_all(&cache_root).unwrap();
    assert_ne!(
        RepositoryCache::open(cache_root, limits()).unwrap().id(),
        id
    );
}

#[tokio::test]
async fn eviction_removes_idle_then_least_recent_entries_and_skips_held_ones() {
    let root = tempfile::tempdir().unwrap();
    let cache_root = root.path().join("repos");
    let mut config = limits();
    let cache = RepositoryCache::open(cache_root.clone(), config.clone()).unwrap();
    for (repository, age_hours) in [(1u64, 48u64), (2, 3), (3, 2), (4, 1)] {
        let lease = cache.lock(key(repository)).await.unwrap();
        std::fs::create_dir_all(&lease.path).unwrap();
        std::fs::write(lease.path.join("pack"), vec![0u8; 1024 * 1024]).unwrap();
        cache.record(key(repository), &lease).unwrap();
        std::fs::File::options()
            .write(true)
            .open(lease.path.join("corfedo-used"))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age_hours * 3600))
            .unwrap();
    }
    // Reopen to read the ages back from disk, then fit two of the remaining three entries.
    drop(cache);
    config.max_bytes = 2 * 1024 * 1024 + 4096;
    let cache = RepositoryCache::open(cache_root, config).unwrap();
    let held = cache.lock(key(2)).await.unwrap();
    cache.evict().unwrap();
    assert!(!cache.path(key(1)).exists(), "idle entry");
    assert!(cache.path(key(2)).exists(), "held entry");
    assert!(!cache.path(key(3)).exists(), "least recent free entry");
    assert!(cache.path(key(4)).exists());
    drop(held);
}

#[tokio::test]
async fn indexer_builds_through_the_cache_and_records_the_built_revision() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, _platform_stop, _platform_task) = FakePlatform::spawn().await;
    let (url, exact, tip) = git_fixture(root.path());
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    config.repository_cache = Some(limits());
    fake.assignments.lock().unwrap().extend([
        assignment(url.clone(), &exact, 61),
        assignment(url, &tip, 62),
    ]);
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let stores = BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        stores,
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    for _ in 0..2 {
        let Event::Complete(result) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
        else {
            unreachable!()
        };
        assert!(matches!(
            result.outcome,
            Some(p::complete_build_request::Outcome::Manifest(_))
        ));
    }
    indexer.drain();
    task.await.unwrap().unwrap();
    let entry = config
        .common
        .data_dir
        .join(format!("repos/entries/{TENANT}/42"));
    assert_eq!(git(&entry, &["rev-parse", "refs/corfedo/last"]), tip);
    assert!(
        RepositoryCache::open(config.common.data_dir.join("repos"), limits())
            .unwrap()
            .bytes()
            > 0
    );
}

const OTHER_TENANT: &str = "33333333-3333-4333-8333-333333333333";
fn tenant_key(tenant: &str, repository: u64) -> EntryKey {
    EntryKey {
        tenant: tenant.parse().unwrap(),
        repository: RepositoryId::new(repository).unwrap(),
    }
}

async fn add_entry(cache: &RepositoryCache, key: EntryKey) {
    let lease = cache.lock(key).await.unwrap();
    std::fs::create_dir_all(&lease.path).unwrap();
    std::fs::write(lease.path.join("pack"), b"objects").unwrap();
    cache.record(key, &lease).unwrap();
}

fn purge(sequence: u64, tenant: &str, repository: Option<u64>) -> p::CachePurge {
    p::CachePurge {
        sequence,
        tenant_id: tenant
            .parse::<TenantId>()
            .unwrap()
            .as_uuid()
            .as_bytes()
            .to_vec(),
        repository_id: repository,
    }
}

/// Runs an indexer with the cache over `fake` until `done` matches an event, then drains it.
async fn run_indexer(
    root: &Path,
    endpoint: String,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<Event>,
    done: impl Fn(&Event) -> bool,
) -> Vec<Event> {
    let mut config = indexer_config(root);
    config.common.platform_endpoint = endpoint;
    config.repository_cache = Some(limits());
    let local = Arc::new(LocalFs::new("local", &root.join("objects")).unwrap());
    let stores = BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        stores,
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let mut seen = vec![];
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let e = events.recv().await.unwrap();
            let finished = done(&e);
            seen.push(e);
            if finished {
                break;
            }
        }
    })
    .await
    .expect("event watchdog");
    indexer.drain();
    task.await.unwrap().unwrap();
    seen
}

fn open_cache(root: &Path) -> Arc<RepositoryCache> {
    Arc::new(RepositoryCache::open(root.join("runtime/repos"), limits()).unwrap())
}

#[tokio::test]
async fn purges_remove_one_repository_or_a_whole_tenant() {
    let root = tempfile::tempdir().unwrap();
    let cache = Arc::new(RepositoryCache::open(root.path().join("repos"), limits()).unwrap());
    for k in [
        tenant_key(TENANT, 1),
        tenant_key(TENANT, 2),
        tenant_key(OTHER_TENANT, 1),
    ] {
        add_entry(&cache, k).await;
    }
    let tenant = TENANT.parse().unwrap();
    cache
        .purge(tenant, Some(RepositoryId::new(1).unwrap()))
        .await
        .unwrap();
    assert!(!cache.path(tenant_key(TENANT, 1)).exists());
    assert!(cache.path(tenant_key(TENANT, 2)).exists());
    // Purging an absent entry succeeds.
    cache
        .purge(tenant, Some(RepositoryId::new(1).unwrap()))
        .await
        .unwrap();
    cache.purge(tenant, None).await.unwrap();
    assert!(!cache.path(tenant_key(TENANT, 2)).exists());
    assert!(cache.path(tenant_key(OTHER_TENANT, 1)).exists());
    assert_eq!(cache.bytes(), b"objects".len() as u64);
}

#[tokio::test]
async fn purge_waits_for_an_entry_in_use() {
    let root = tempfile::tempdir().unwrap();
    let cache = Arc::new(RepositoryCache::open(root.path().join("repos"), limits()).unwrap());
    add_entry(&cache, key(42)).await;
    let held = cache.lock(key(42)).await.unwrap();
    let purging = {
        let cache = cache.clone();
        tokio::spawn(async move {
            cache
                .purge(
                    TENANT.parse().unwrap(),
                    Some(RepositoryId::new(42).unwrap()),
                )
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!purging.is_finished());
    assert!(cache.path(key(42)).exists());
    drop(held);
    purging.await.unwrap().unwrap();
    assert!(!cache.path(key(42)).exists());
}

#[tokio::test]
async fn indexer_reports_its_cache_id() {
    let root = tempfile::tempdir().unwrap();
    let (_fake, endpoint, mut events, _platform_stop, _platform_task) = FakePlatform::spawn().await;
    let seen = run_indexer(root.path(), endpoint, &mut events, |e| {
        matches!(e, Event::Register(_))
    })
    .await;
    let Some(Event::Register(registration)) = seen.last() else {
        unreachable!()
    };
    let Some(p::register_node_request::Capacity::Indexer(capabilities)) = &registration.capacity
    else {
        panic!("indexer capacity")
    };
    assert_eq!(
        capabilities.cache_id,
        open_cache(root.path()).id().as_bytes().to_vec()
    );
}

#[tokio::test]
async fn new_cache_starts_at_the_end_of_the_purge_feed() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, _platform_stop, _platform_task) = FakePlatform::spawn().await;
    fake.purges
        .lock()
        .unwrap()
        .extend([purge(4, TENANT, Some(42)), purge(5, TENANT, None)]);
    let seen = run_indexer(root.path(), endpoint, &mut events, |e| {
        matches!(e, Event::Purges(Some(5)))
    })
    .await;
    assert!(seen.iter().any(|e| matches!(e, Event::Purges(None))));
    assert_eq!(open_cache(root.path()).purge_position().unwrap(), Some(5));
}

#[tokio::test]
async fn indexer_applies_purge_pages_in_order() {
    let root = tempfile::tempdir().unwrap();
    let cache = open_cache(root.path());
    for k in [
        tenant_key(TENANT, 1),
        tenant_key(TENANT, 2),
        tenant_key(TENANT, 3),
        tenant_key(OTHER_TENANT, 1),
        tenant_key(OTHER_TENANT, 2),
    ] {
        add_entry(&cache, k).await;
    }
    cache.store_purge_position(10).unwrap();
    drop(cache);
    let (fake, endpoint, mut events, _platform_stop, _platform_task) = FakePlatform::spawn().await;
    fake.purges.lock().unwrap().extend([
        purge(10, TENANT, Some(3)),
        purge(11, TENANT, Some(1)),
        purge(12, OTHER_TENANT, None),
        purge(14, TENANT, Some(9)),
    ]);
    fake.purge_page
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let seen = run_indexer(root.path(), endpoint, &mut events, |e| {
        matches!(e, Event::Purges(Some(14)))
    })
    .await;
    let positions: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            Event::Purges(position) => Some(*position),
            _ => None,
        })
        .collect();
    // Each page with more entries is followed at once by the next call.
    assert!(positions.starts_with(&[Some(10), Some(11), Some(12), Some(14)]));
    let cache = open_cache(root.path());
    assert_eq!(cache.purge_position().unwrap(), Some(14));
    assert!(!cache.path(tenant_key(TENANT, 1)).exists());
    assert!(cache.path(tenant_key(TENANT, 2)).exists());
    assert!(
        cache.path(tenant_key(TENANT, 3)).exists(),
        "before the position"
    );
    assert!(!cache.path(tenant_key(OTHER_TENANT, 1)).exists());
    assert!(!cache.path(tenant_key(OTHER_TENANT, 2)).exists());
}

#[tokio::test]
async fn expired_purge_position_wipes_the_cache_and_keeps_its_id() {
    let root = tempfile::tempdir().unwrap();
    let cache = open_cache(root.path());
    let id = cache.id();
    add_entry(&cache, tenant_key(TENANT, 1)).await;
    add_entry(&cache, tenant_key(OTHER_TENANT, 2)).await;
    cache.store_purge_position(3).unwrap();
    drop(cache);
    let (fake, endpoint, mut events, _platform_stop, _platform_task) = FakePlatform::spawn().await;
    fake.purge_floor
        .store(7, std::sync::atomic::Ordering::SeqCst);
    fake.purges.lock().unwrap().push(purge(9, TENANT, Some(5)));
    run_indexer(root.path(), endpoint, &mut events, |e| {
        matches!(e, Event::Purges(Some(9)))
    })
    .await;
    let cache = open_cache(root.path());
    assert_eq!(cache.id(), id);
    assert_eq!(cache.purge_position().unwrap(), Some(9));
    assert!(!cache.path(tenant_key(TENANT, 1)).exists());
    assert!(!cache.path(tenant_key(OTHER_TENANT, 2)).exists());
    assert_eq!(cache.bytes(), 0);
}
