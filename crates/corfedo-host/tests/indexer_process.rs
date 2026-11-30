#[path = "../../../tests/runtime/mod.rs"]
mod support;
use std::time::Duration;
use support::*;

fn indexer(variables: Vec<(String, String)>) -> std::process::Command {
    engine(env!("CARGO_BIN_EXE_corfedo-engine"), "indexer", variables)
}

#[tokio::test]
async fn indexer_mode_registers_heartbeats_and_exits_on_sigterm_without_a_stop_call() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, stop, server) = FakePlatform::spawn().await;
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    let mut child = tokio::process::Command::from(indexer(indexer_variables(&config)))
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    event(&mut events, |e| {
        matches!(
            e,
            Event::Heartbeat(h) if h.indexer.as_ref().is_some_and(|w| w.occupied_slots == 0)
        )
    })
    .await;
    signal(&child, "TERM");
    assert!(
        tokio::time::timeout(Duration::from_secs(30), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    stop.cancel();
    server.await.unwrap();
    drop(fake);
    while let Some(event) = events.recv().await {
        assert!(!matches!(event, Event::Stop(_)), "{event:?}");
    }
}

#[test]
fn indexer_mode_names_missing_and_foreign_variables() {
    let result = indexer(vec![("CORFEDO_GATEWAY_IDS".into(), "x".into())])
        .output()
        .unwrap();
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    for name in [
        "CORFEDO_PLATFORM_ENDPOINT",
        "CORFEDO_SLOTS",
        "CORFEDO_MAX_BUILD_MEMORY_BYTES",
        "unknown variables: CORFEDO_GATEWAY_IDS",
    ] {
        assert!(error.contains(name), "{name} in {error}");
    }
}
