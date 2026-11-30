#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::search::{Node, control};
use support::*;
use tokio_util::sync::CancellationToken;
#[tokio::test]
async fn rejected_or_invalid_selection_never_starts_assignment_watch() {
    for response in incompatible_registration_responses() {
        let root = tempfile::tempdir().unwrap();
        let (fake, endpoint, mut events, stop, server) = FakePlatform::spawn().await;
        *fake.registration_override.lock().unwrap() = Some(response);
        let mut config = node_config(root.path());
        config.common.platform_endpoint = endpoint;
        let platform = support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Search,
        );
        let node = Node::open(config, Default::default()).unwrap();
        assert!(
            control::run(
                node,
                platform,
                CancellationToken::new(),
                std::future::ready(()),
            )
            .await
            .is_err()
        );
        let mut registrations = 0;
        while let Ok(event) = events.try_recv() {
            match event {
                Event::Register(_) => registrations += 1,
                Event::Watch | Event::Ready(_) | Event::Heartbeat(_) => {
                    panic!("incompatible node advanced")
                }
                _ => {}
            }
        }
        assert_eq!(registrations, 1);
        stop.cancel();
        server.await.unwrap();
    }
}
