use corfedo_protocol::engine as p;
use corfedo_runtime::compatibility::validate_acceptance;

#[test]
fn each_role_accepts_only_wire_one() {
    for role in [p::NodeRole::Search, p::NodeRole::Indexer] {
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
                protocol_version == 1
            );
        }
    }
}
