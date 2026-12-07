use corfedo_protocol::engine as p;
use corfedo_runtime::compatibility::validate_acceptance;

#[test]
fn each_role_accepts_only_the_wire_versions_it_implements() {
    for (role, implemented) in [
        (p::NodeRole::Search, &[1, 2][..]),
        (p::NodeRole::Indexer, &[1][..]),
    ] {
        for protocol_version in [0, 1, 2, 3] {
            let response = p::RegisterNodeResponse {
                decision: p::LifecycleDecision::Accepted as i32,
                selection: Some(p::EngineCompatibilitySelection {
                    protocol_version,
                    artifact_format: 1,
                }),
                ..Default::default()
            };
            assert_eq!(
                validate_acceptance(&response, role).is_ok(),
                implemented.contains(&protocol_version)
            );
        }
    }
}
