use corfedo_discovery::DiscoveryError;
use corfedo_host::search::load_error::LoadFailure;

#[test]
fn only_invalid_module_records_are_artifact_failures() {
    let classify = |e: DiscoveryError| LoadFailure::classify(&anyhow::Error::from(e));
    for error in [
        DiscoveryError::Invalid("artifact order"),
        DiscoveryError::Cancelled,
    ] {
        let failure = classify(error);
        assert_eq!(failure, LoadFailure::Internal);
        assert!(failure.retryable());
    }
    assert_eq!(classify(DiscoveryError::Artifact), LoadFailure::Artifact);
    assert_eq!(
        classify(DiscoveryError::IndexLimit),
        LoadFailure::MemoryEstimate
    );
}
