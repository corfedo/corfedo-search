#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::{
    Node,
    server::{Services, serve},
};
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, net::SocketAddr, sync::Arc};
use support::*;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use tonic_health::pb::{HealthCheckRequest, health_client::HealthClient};

async fn check(channel: Channel) -> Result<(), tonic::Status> {
    HealthClient::new(channel)
        .check(HealthCheckRequest::default())
        .await
        .map(|_| ())
}

fn source_chain(status: &tonic::Status) -> String {
    let mut chain = String::new();
    let mut source = std::error::Error::source(status);
    while let Some(error) = source {
        chain.push_str(&format!("{error:?}\n"));
        source = error.source();
    }
    chain
}

fn channel(address: SocketAddr, tls: ClientTlsConfig) -> Channel {
    Endpoint::from_shared(format!("https://{address}"))
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect_lazy()
}

async fn serving(
    root: &std::path::Path,
) -> (
    SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let config = node_config(root);
    let local = Arc::new(LocalFs::new("local", &root.join("objects")).unwrap());
    let node = Node::open(
        config,
        BTreeMap::from([("local".into(), local as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let server = tokio::spawn(serve(
        Services { node },
        listener,
        search_identity(),
        stop.clone(),
    ));
    (address, stop, server)
}

#[tokio::test]
async fn the_listener_serves_only_gateway_identities_under_its_ca() {
    let root = tempfile::tempdir().unwrap();
    let (address, stop, server) = serving(root.path()).await;

    check(tls().channel(address))
        .await
        .expect("a Gateway trusting the CA");

    let anonymous = ClientTlsConfig::new().ca_certificate(tonic::transport::Certificate::from_pem(
        std::fs::read(&tls().ca).unwrap(),
    ));
    let refused = check(channel(address, anonymous)).await.unwrap_err();
    assert_ne!(
        refused.code(),
        tonic::Code::Ok,
        "a caller without a certificate is refused: {refused:?}"
    );

    for other in [
        tls::CONTROL_ID.to_owned(),
        tls::engine_id("search", "other-node"),
    ] {
        let pair = tls().issue(&format!("caller-{}", other.len()), &other);
        let refused = check(channel(address, tls().client_as(&pair)))
            .await
            .unwrap_err();
        assert_ne!(
            refused.code(),
            tonic::Code::Ok,
            "{other} is not a Gateway: {refused:?}"
        );
    }

    let other = tls::Material::generate(&root.path().join("other-ca"));
    let refused = check(channel(address, other.client())).await.unwrap_err();
    assert_eq!(refused.code(), tonic::Code::Unavailable, "{refused:?}");
    assert!(
        source_chain(&refused).contains("InvalidCertificate"),
        "a client trusting another CA rejects the server certificate: {refused:?}"
    );

    let plaintext = Endpoint::from_shared(format!("http://{address}"))
        .unwrap()
        .connect_lazy();
    assert!(
        check(plaintext).await.is_err(),
        "a plaintext client receives no HTTP/2 response"
    );

    check(tls().channel(address))
        .await
        .expect("refused handshakes leave the listener serving");
    stop.cancel();
    server.await.unwrap().unwrap();
}

#[test]
fn unusable_identity_material_fails_at_start() {
    use corfedo_runtime::identity::{Credentials, EngineRole};
    let root = tempfile::tempdir().unwrap();
    let files = |pair: &tls::Pair| corfedo_runtime::identity::IdentityFiles {
        certificate: pair.certificate.clone(),
        key: pair.key.clone(),
        trust_bundle: tls().ca.clone(),
    };
    Credentials::load(files(&tls().search), EngineRole::Search).unwrap();
    let mut missing = files(&tls().search);
    missing.key = root.path().join("missing.key");
    assert!(Credentials::load(missing.clone(), EngineRole::Search).is_err());
    std::fs::write(&missing.key, "not a key").unwrap();
    assert!(Credentials::load(missing, EngineRole::Search).is_err());
    let mut mismatched = files(&tls().search);
    mismatched.key = tls().indexer.key.clone();
    assert!(
        Credentials::load(mismatched, EngineRole::Search).is_err(),
        "a key of another certificate"
    );
    assert!(
        Credentials::load(files(&tls().indexer), EngineRole::Search).is_err(),
        "an indexer certificate"
    );
    assert!(
        Credentials::load(files(&tls().gateway), EngineRole::Search).is_err(),
        "a profile certificate"
    );
    // A certificate of another CA is a readiness problem: a restart cannot fix it, a replacement can.
    let other = tls::Material::generate(&root.path().join("other-ca"));
    let mut untrusted = files(&other.search);
    untrusted.trust_bundle = tls().ca.clone();
    let credentials = Credentials::load(untrusted, EngineRole::Search).unwrap();
    assert!(
        credentials
            .reload()
            .unwrap()
            .contains("does not chain to the trust bundle")
    );
}

#[test]
fn a_chain_failure_is_logged_when_it_starts_and_when_it_ends() {
    use corfedo_runtime::identity::{Credentials, EngineRole};
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;
    #[derive(Clone, Default)]
    struct Chain(Arc<Mutex<Vec<tracing::Level>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Chain {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().name() == "workload_identity_chain" {
                self.0.lock().unwrap().push(*event.metadata().level());
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    let material = tls::Material::generate(&root.path().join("material"));
    let expired = material.issue_valid(
        "expired",
        &tls::engine_id("search", tls::NODE_ID),
        &[
            "-not_before",
            "20250101000000Z",
            "-not_after",
            "20250102000000Z",
        ],
    );
    let files = corfedo_runtime::identity::IdentityFiles {
        certificate: root.path().join("tls.crt"),
        key: root.path().join("tls.key"),
        trust_bundle: material.ca.clone(),
    };
    let replace = |pair: &tls::Pair| {
        std::fs::copy(&pair.certificate, &files.certificate).unwrap();
        std::fs::copy(&pair.key, &files.key).unwrap();
    };
    replace(&expired);
    let credentials = Credentials::load(files.clone(), EngineRole::Search).unwrap();
    let events = Chain::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(events.clone()));
    tracing::dispatcher::with_default(&dispatch, || {
        for _ in 0..3 {
            assert!(credentials.reload().is_some());
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }
        replace(&material.search);
        assert_eq!(credentials.reload(), None);
        assert_eq!(credentials.reload(), None);
    });
    assert_eq!(
        *events.0.lock().unwrap(),
        [tracing::Level::ERROR, tracing::Level::INFO]
    );
}
