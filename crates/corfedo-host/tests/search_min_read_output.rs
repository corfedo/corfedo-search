//! A search node loads output built at `MIN_READ_OUTPUT_REVISION`, the oldest revision it reports at registration.
//! `tests/fixtures/min-read-output` holds the manifest (as JSON) and shards of a build at that revision, so a
//! release that stops reading that output fails here instead of on Control's served builds.
//!
//! While `MIN_READ_OUTPUT_REVISION` equals `OUTPUT_REVISION`, `CORFEDO_UPDATE_MIN_READ_FIXTURE=1` records the fixture
//! from this release's output. A minimum below the current revision keeps the fixture built by the release whose
//! output revision it is.
#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::Node;
use corfedo_indexer::{MIN_READ_OUTPUT_REVISION, OUTPUT_REVISION};
use corfedo_model::{ArtifactKind, ArtifactReference, BuildManifest};
use corfedo_protocol::engine as p;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use support::*;
use tokio_util::sync::CancellationToken;

const UPDATE: &str = "CORFEDO_UPDATE_MIN_READ_FIXTURE";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/min-read-output")
}

fn served(reference: &ArtifactReference) -> bool {
    reference.kind() == ArtifactKind::Shard
}

/// Replaces the fixture with this release's output for a small crate.
fn record(root: &Path) {
    let output = build(
        root,
        701,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"min-read\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("src/lib.rs", "pub fn oldest_readable_output() {}\n"),
        ],
        4096,
    );
    let objects = fixture().join("objects");
    if objects.exists() {
        std::fs::remove_dir_all(&objects).unwrap();
    }
    for (reference, path) in output.artifacts.iter().filter(|(a, _)| served(a)) {
        let to = objects.join(reference.location().key().as_str());
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(path, to).unwrap();
    }
    let manifest = serde_json::to_string_pretty(&output.manifest).unwrap() + "\n";
    std::fs::write(fixture().join("manifest.json"), manifest).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn output_at_the_oldest_readable_revision_loads() {
    let root = tempfile::tempdir().unwrap();
    if std::env::var_os(UPDATE).is_some() {
        assert_eq!(
            MIN_READ_OUTPUT_REVISION, OUTPUT_REVISION,
            "this release builds revision {OUTPUT_REVISION}; the fixture at revision {MIN_READ_OUTPUT_REVISION} comes from the release that builds it"
        );
        record(root.path());
    }
    let manifest: BuildManifest =
        serde_json::from_slice(&std::fs::read(fixture().join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        manifest.output_revision(),
        MIN_READ_OUTPUT_REVISION,
        "the fixture is output revision {}; record it at MIN_READ_OUTPUT_REVISION",
        manifest.output_revision()
    );
    let loaded: Vec<_> = manifest.artifacts().iter().filter(|a| served(a)).collect();
    let store = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    for reference in &loaded {
        let path = fixture()
            .join("objects")
            .join(reference.location().key().as_str());
        store.publish(&path, reference).await.unwrap();
    }
    let node = Node::open(
        node_config(root.path()),
        BTreeMap::from([("local".into(), store as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(node.clone().run_scheduler(stop.clone()));
    let mut desired = snapshot(&node.identity, 1, None);
    desired.search = loaded
        .iter()
        .filter(|a| a.kind() == ArtifactKind::Shard)
        .map(|a| p::SearchPlacement {
            artifact: Some((*a).into()),
            assignment_revision: 1,
        })
        .collect();
    let entries = desired.search.len();
    assert!(entries > 0, "the fixture holds shards");
    assign(&node, desired).await.unwrap();

    let ready = p::PlacementState::Ready as i32;
    let failed = p::PlacementState::Failed as i32;
    let mut changed = node.subscribe();
    let report = loop {
        let report = node.readiness();
        let states: Vec<_> = report.artifacts.iter().map(|a| a.state).collect();
        if states.len() == entries && states.iter().all(|s| *s == ready || *s == failed) {
            break report;
        }
        tokio::time::timeout(Duration::from_secs(30), changed.changed())
            .await
            .expect("readiness watchdog")
            .unwrap();
    };
    assert_eq!(
        entry_states(&report),
        vec![(p::PlacementState::Ready, None); entries]
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}
