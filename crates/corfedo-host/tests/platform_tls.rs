#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_protocol::engine as p;
use corfedo_runtime::{CONNECT_TIMEOUT, identity::EngineRole};
use std::time::Duration;
use support::*;
use tokio::io::AsyncReadExt;

fn source_chain(status: &tonic::Status) -> String {
    let mut chain = String::new();
    let mut source = std::error::Error::source(status);
    while let Some(error) = source {
        chain.push_str(&format!("{error:?}\n"));
        source = error.source();
    }
    chain
}

async fn stop(platform: &corfedo_runtime::Platform) -> Result<(), tonic::Status> {
    platform
        .lifecycle()
        .stop_node(platform.request(p::StopNodeRequest {
            node: Some(p::NodeIdentity {
                node_id: tls::NODE_ID.into(),
                incarnation: vec![1; 16],
            }),
        }))
        .await
        .map(|_| ())
}

#[tokio::test]
async fn the_node_accepts_only_a_configured_control_identity() {
    let root = tempfile::tempdir().unwrap();
    let (_fake, endpoint, _events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = node_config(root.path());
    config.common.platform_endpoint = endpoint;

    // The controlled platform answers, so the handshake passed in both directions.
    let reached = stop(&platform(&config.common, EngineRole::Search)).await;
    assert!(
        !matches!(&reached, Err(s) if matches!(s.code(), tonic::Code::Unavailable | tonic::Code::Unknown)),
        "Control presenting its configured ID answers: {reached:?}"
    );

    config.common.control_ids = vec![tls::GATEWAY_ID.into()];
    let refused = stop(&platform(&config.common, EngineRole::Search))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), tonic::Code::Unavailable, "{refused:?}");
    assert!(
        source_chain(&refused).contains("ApplicationVerificationFailure"),
        "{refused:?}"
    );

    server_stop.cancel();
    server.await.unwrap();
}

#[tokio::test]
async fn an_unanswered_connection_attempt_ends_at_the_connect_timeout_and_the_next_call_connects() {
    let root = tempfile::tempdir().unwrap();
    let (fake, _, mut events, other_stop, other) = FakePlatform::spawn().await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = node_config(root.path());
    config.common.platform_endpoint = format!("https://{}", silent.local_addr().unwrap());
    config.common.rpc_timeout_ms = 15_000;
    let platform = platform(&config.common, EngineRole::Search);

    let asked = tokio::time::Instant::now();
    let call = tokio::spawn({
        let platform = platform.clone();
        async move { stop(&platform).await }
    });
    // The peer accepts the connection and reads the record with the ClientHello: a handshake record (22) whose
    // message is a ClientHello (1).
    let (mut held, _) = silent.accept().await.unwrap();
    let mut header = [0; 6];
    held.read_exact(&mut header).await.unwrap();
    assert_eq!((header[0], header[5]), (22, 1), "{header:?}");
    let mut rest = vec![0; usize::from(u16::from_be_bytes([header[3], header[4]])) - 1];
    held.read_exact(&mut rest).await.unwrap();
    assert!(asked.elapsed() < CONNECT_TIMEOUT, "{:?}", asked.elapsed());
    // The peer keeps the connection and never answers the handshake. From here only the clock moves.
    tokio::time::pause();
    let failed = call.await.unwrap().unwrap_err();
    let waited = asked.elapsed();
    assert!(
        (CONNECT_TIMEOUT..CONNECT_TIMEOUT + Duration::from_secs(1)).contains(&waited),
        "{waited:?}: {failed:?}"
    );
    assert!(corfedo_runtime::reconnectable(&failed), "{failed:?}");

    // Control answers on the address from now on; the clock runs for the calls it serves.
    tokio::time::resume();
    drop(held);
    let (server_stop, server) = fake.serve(silent);
    stop(&platform).await.expect("a new connection is opened");
    event(&mut events, |e| matches!(e, Event::Stop(_))).await;

    for (stop, server) in [(server_stop, server), (other_stop, other)] {
        stop.cancel();
        server.await.unwrap();
    }
}
