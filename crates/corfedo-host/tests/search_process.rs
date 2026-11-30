#[path = "../../../tests/runtime/mod.rs"]
mod support;
use std::time::Duration;
use support::*;

fn search(variables: Vec<(String, String)>) -> std::process::Command {
    engine(env!("CARGO_BIN_EXE_corfedo-engine"), "search", variables)
}

/// A search process registers and heartbeats; on `name` it announces its stop to Control and exits successfully.
async fn stops_on(name: &str) {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.desired.lock().unwrap().snapshot_revision = 1;
    let mut child = tokio::process::Command::from(search(search_variables(&config)))
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let registered = event(&mut events, |e| matches!(e, Event::Register(_))).await;
    event(&mut events, |e| matches!(e, Event::Heartbeat(_))).await;
    signal(&child, name);
    assert!(
        tokio::time::timeout(Duration::from_secs(30), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let announced = event(&mut events, |e| matches!(e, Event::Stop(_))).await;
    assert!(
        matches!((&registered, &announced), (Event::Register(r), Event::Stop(s)) if r.node == s.node)
    );
    stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn search_mode_registers_heartbeats_and_announces_its_stop_on_sigterm() {
    stops_on("TERM").await;
}

#[tokio::test]
async fn search_mode_announces_its_stop_on_sigint() {
    stops_on("INT").await;
}

/// The standard error of a search process that does not start with `variables`.
fn refused(variables: Vec<(String, String)>) -> String {
    let result = search(variables).output().unwrap();
    assert!(!result.status.success());
    String::from_utf8_lossy(&result.stderr).into_owned()
}

#[test]
fn search_mode_names_every_missing_variable() {
    let error = refused(Vec::new());
    for name in [
        "CORFEDO_PLATFORM_ENDPOINT",
        "CORFEDO_IDENTITY_KEY",
        "CORFEDO_STORAGE_BACKENDS",
        "CORFEDO_ADVERTISED_ENDPOINT",
        "CORFEDO_MAX_MEMORY_BYTES",
    ] {
        assert!(error.contains(name), "{name} in {error}");
    }
}

#[test]
fn engine_requires_a_known_mode() {
    let missing = std::process::Command::new(env!("CARGO_BIN_EXE_corfedo-engine"))
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let unknown = std::process::Command::new(env!("CARGO_BIN_EXE_corfedo-engine"))
        .arg("proxy")
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    let help = std::process::Command::new(env!("CARGO_BIN_EXE_corfedo-engine"))
        .arg("--help")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(help.status.success() && text.contains("search") && text.contains("indexer"));
}

#[test]
fn search_mode_rejects_unknown_and_invalid_variables() {
    let root = tempfile::tempdir().unwrap();
    let config = node_config(root.path());
    let mut variables = search_variables(&config);
    variables.push(("CORFEDO_CONFIG".into(), "/etc/corfedo/search.json".into()));
    let error = refused(variables);
    assert!(
        error.contains("unknown variables: CORFEDO_CONFIG"),
        "{error}"
    );

    let mut invalid = config.clone();
    invalid.advertised_endpoint = "http://search.example.internal:8443".into();
    let error = refused(search_variables(&invalid));
    assert!(
        error.contains("invalid configuration in the environment")
            && error.contains("CORFEDO_ADVERTISED_ENDPOINT")
            && error.contains("plaintext endpoints must be loopback"),
        "{error}"
    );
}

#[tokio::test]
async fn an_empty_log_filter_is_the_default_filter() {
    let root = tempfile::tempdir().unwrap();
    let (fake, endpoint, mut events, stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;
    fake.desired.lock().unwrap().snapshot_revision = 1;
    let mut variables = search_variables(&config);
    variables.push(("CORFEDO_LOG".into(), String::new()));
    let child = tokio::process::Command::from(search(variables))
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    event(&mut events, |e| matches!(e, Event::Heartbeat(_))).await;
    signal(&child, "TERM");
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(log.contains(r#""level":"INFO""#), "{log}");
    stop.cancel();
    server.await.unwrap();
}
