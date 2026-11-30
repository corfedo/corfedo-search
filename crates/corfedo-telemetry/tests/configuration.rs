use corfedo_telemetry::*;
#[test]
fn role_names_and_filter_policy() {
    assert_eq!(EngineRole::Search.as_str(), "corfedo-search");
    assert_eq!(EngineRole::Indexer.as_str(), "corfedo-indexer");
    assert!(subscriber("corfedo=debug").is_ok());
    assert!(subscriber("corfedo=invalid").is_err());
}
