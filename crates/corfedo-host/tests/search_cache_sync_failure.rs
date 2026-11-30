#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::cache::Cache;
use support::*;

#[test]
fn metadata_sync_failure_keeps_data_and_can_retry() {
    use std::sync::Mutex;
    use tracing_subscriber::layer::SubscriberExt;
    struct HideDirectory(Mutex<Option<(std::path::PathBuf, std::path::PathBuf)>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for HideDirectory {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().name() == "corfedo_cache_eviction_sync"
                && let Some((from, to)) = self.0.lock().unwrap().take()
            {
                std::fs::rename(from, to).unwrap();
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    let output = build(root.path(), 604, &[("a.rs", "pub fn retained() {}")], 4096);
    let (reference, path) = &output.artifacts[0];
    let cache = Cache::open(root.path().join("cache")).unwrap();
    let stage = root.path().join("stage");
    std::fs::copy(path, &stage).unwrap();
    let record = cache.commit(&stage, reference.clone()).unwrap();
    let hidden = root.path().join("temporarily-unavailable");
    let layer = HideDirectory(Mutex::new(Some((cache.root().to_owned(), hidden.clone()))));
    let result =
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), || {
            cache.evict(&record)
        });
    assert!(result.is_err(), "directory sync must fail");
    assert!(
        hidden.join(&record.file).exists(),
        "failed metadata sync must precede data deletion"
    );
    std::fs::rename(hidden, cache.root()).unwrap();
    cache.evict(&record).unwrap();
    assert_eq!(std::fs::read_dir(cache.root()).unwrap().count(), 0);
}
