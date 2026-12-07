use corfedo_protocol::{FILE_DESCRIPTOR_SET, engine as p};
use prost::Message;
#[test]
fn schema_ownership_and_service_paths() {
    let descriptor = prost_types::FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).unwrap();
    let mut engine: Vec<_> = descriptor
        .file
        .iter()
        .filter(|f| f.package.as_deref() == Some("corfedo.engine.v1"))
        .collect();
    engine.sort_by_key(|f| f.name.as_deref());
    let expected = [
        "common", "content", "fleet", "indexer", "indexing", "node", "query",
    ];
    assert_eq!(engine.len(), 7);
    for (f, n) in engine.iter().zip(expected) {
        assert_eq!(
            f.name.as_deref(),
            Some(format!("corfedo/engine/v1/{n}.proto").as_str())
        );
        assert_eq!(
            f.options.as_ref().unwrap().csharp_namespace.as_deref(),
            Some("Corfedo.Engine.Protocol.V1")
        );
        assert!(
            f.dependency
                .iter()
                .all(|d| d.starts_with("corfedo/engine/v1/")
                    || d == "google/protobuf/timestamp.proto")
        );
    }
    let mut paths: Vec<_> = engine
        .iter()
        .flat_map(|f| f.service.iter())
        .flat_map(|s| {
            s.method.iter().map(move |m| {
                format!(
                    "/corfedo.engine.v1.{}/{}",
                    s.name.as_deref().unwrap(),
                    m.name.as_deref().unwrap()
                )
            })
        })
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 21);
    assert!(paths.contains(&"/corfedo.engine.v1.EngineQuery/ModuleStatistics".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineQuery/RankModules".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineQuery/LookupSymbols".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineQuery/FindUsages".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineQuery/Search".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineQuery/Tally".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.BuildCoordinator/CompleteBuild".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.BuildCoordinator/ListCachePurges".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineFleet/WatchAssignments".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineFleet/ReportReadiness".into()));
    assert!(paths.contains(&"/corfedo.engine.v1.EngineNodeLifecycle/StopNode".into()));
    // Field numbers run from 1 and enum values from 0 in declaration order, without gaps.
    for f in &engine {
        for m in &f.message_type {
            let numbers: Vec<_> = m.field.iter().map(|x| x.number()).collect();
            let expected: Vec<_> = (1..=m.field.len() as i32).collect();
            assert_eq!(numbers, expected, "{}", m.name());
        }
        for e in &f.enum_type {
            let values: Vec<_> = e.value.iter().map(|x| x.number()).collect();
            let expected: Vec<_> = (0..e.value.len() as i32).collect();
            assert_eq!(values, expected, "{}", e.name());
        }
    }
    let query = engine
        .iter()
        .find(|f| f.name.as_deref().unwrap().ends_with("query.proto"))
        .unwrap();
    let filter = query
        .message_type
        .iter()
        .find(|m| m.name.as_deref() == Some("FilterNode"))
        .unwrap();
    assert!(
        !filter
            .field
            .iter()
            .any(|f| f.name.as_deref() == Some("repo"))
    );
    // Both service directions are usable by the Rust composition.
    let _ =
        std::mem::size_of::<p::engine_query_client::EngineQueryClient<tonic::transport::Channel>>();
    let _ = std::mem::size_of::<
        p::build_coordinator_client::BuildCoordinatorClient<tonic::transport::Channel>,
    >();
}

#[test]
fn runtime_fields_have_explicit_credential_policy_and_catalog_provenance() {
    let descriptor = prost_types::FileDescriptorSet::decode(FILE_DESCRIPTOR_SET).unwrap();
    for (message, fields) in [
        ("CloneConfiguration", vec!["credential"]),
        ("CloneCredential", vec!["http_basic", "expires_at"]),
        ("HttpBasicCredential", vec!["username", "password"]),
        (
            "ExtractionPolicy",
            vec!["include_overrides", "include_dependency_files"],
        ),
        (
            "RegisterNodeRequest",
            vec![
                "engine_release",
                "supported_protocol_versions",
                "supported_artifact_formats",
                "storage_backends",
            ],
        ),
        (
            "SearchCapacity",
            vec![
                "max_assignments",
                "max_artifact_bytes",
                "managed_memory_bytes",
                "min_output_revision",
            ],
        ),
        (
            "RegisterNodeResponse",
            vec!["selection", "rejection_reason"],
        ),
    ] {
        let found = descriptor
            .file
            .iter()
            .flat_map(|f| &f.message_type)
            .find(|m| m.name.as_deref() == Some(message))
            .unwrap();
        for field in fields {
            assert!(found.field.iter().any(|f| f.name.as_deref() == Some(field)));
        }
    }
}
