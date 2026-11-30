use corfedo_runtime::*;
#[test]
fn invalid_identity_timing_storage_and_capacity_values_fail_explicitly() {
    let root = tempfile::tempdir().unwrap();
    let common = CommonConfig {
        platform_endpoint: "https://127.0.0.1:1".into(),
        identity: IdentityConfig {
            certificate: root.path().join("node.crt"),
            key: root.path().join("node.key"),
        },
        trust_bundle: root.path().join("ca.crt"),
        control_ids: vec!["spiffe://corfedo.test/profile/control".into()],
        zone: None,
        data_dir: root.path().join("data"),
        heartbeat_ms: 20,
        rpc_timeout_ms: 100,
        retry_ms: 20,
        shutdown_ms: 100,
        storage: vec![StorageConfig::Local {
            backend: "local".into(),
            root: root.path().join("objects"),
        }],
    };
    common.validate().unwrap();
    let mut node = SearchConfig {
        common: common.clone(),
        listen: "127.0.0.1:0".parse().unwrap(),
        advertised_endpoint: "https://127.0.0.1:1".into(),
        gateway_ids: vec!["spiffe://corfedo.test/profile/gateway".into()],
        loads: 1,
        transfer_bytes: 1024,
        max_memory_bytes: 9000,
        memory_headroom_bytes: None,
        max_disk_bytes: 9000,
        max_assignments: 10,
        compute_slots: 1,
        compute_queue: 0,
        query_threads: None,
        tenant_workers: None,
        eviction_grace_ms: 100,
        compaction_ms: 100,
    };
    node.validate().unwrap();
    node.validate_trust_domain("corfedo.test").unwrap();
    assert!(
        node.validate_trust_domain("other.test").is_err(),
        "peer IDs outside the certificate's trust domain"
    );
    let mut invalid_node = node.clone();
    invalid_node.common.identity.key = "node.key".into();
    assert!(invalid_node.validate().is_err(), "relative identity path");
    invalid_node = node.clone();
    invalid_node.common.trust_bundle = "ca.crt".into();
    assert!(
        invalid_node.validate().is_err(),
        "relative trust bundle path"
    );
    for ids in [
        vec![],
        vec!["https://corfedo.test/profile/gateway".to_owned()],
        vec!["spiffe://corfedo.test/a/../b".to_owned()],
    ] {
        invalid_node = node.clone();
        invalid_node.gateway_ids = ids.clone();
        assert!(invalid_node.validate().is_err(), "gateway IDs {ids:?}");
        invalid_node = node.clone();
        invalid_node.common.control_ids = ids.clone();
        assert!(invalid_node.validate().is_err(), "control IDs {ids:?}");
    }
    invalid_node = node.clone();
    invalid_node.common.zone = Some("eu-central-1a".into());
    invalid_node.validate().unwrap();
    for zone in ["", "a\nb", &"z".repeat(65)] {
        invalid_node.common.zone = Some(zone.into());
        assert!(invalid_node.validate().is_err(), "zone {zone:?}");
    }
    invalid_node = node.clone();
    invalid_node.advertised_endpoint = "http://127.0.0.1:1".into();
    assert!(
        invalid_node.validate().is_err(),
        "plaintext advertised endpoint"
    );
    invalid_node = node.clone();
    invalid_node.listen = "0.0.0.0:8443".parse().unwrap();
    invalid_node.validate().unwrap();
    let mut capacity = node.clone();
    capacity.max_assignments = 16_384;
    capacity.validate().unwrap();
    capacity.max_assignments = 16_385;
    assert!(
        capacity.validate().is_err(),
        "assignments above the node cap"
    );
    assert_eq!(node.memory_headroom(), 3000);
    node.memory_headroom_bytes = Some(9000);
    assert!(node.validate().is_err());
    // The compaction reserve, 1/32 of the memory, leaves loads nothing.
    node.memory_headroom_bytes = Some(9000 - 9000 / 32);
    assert!(node.validate().is_err());
    node.memory_headroom_bytes = Some(4500);
    node.validate().unwrap();
    assert_eq!(node.memory_headroom(), 4500);
    assert_eq!(node.compaction_reserve(), 281);
    assert_eq!(node.managed_memory_bytes(), 9000 - 4500 - 281);
    let mut invalid = common.clone();
    invalid.heartbeat_ms = 0;
    assert!(invalid.validate().is_err());
    invalid = common.clone();
    invalid.storage.push(invalid.storage[0].clone());
    assert!(invalid.validate().is_err());
    invalid = common.clone();
    invalid.platform_endpoint = "http://remote.example.invalid".into();
    assert!(invalid.validate().is_err());
    invalid = common.clone();
    invalid.platform_endpoint = "http://127.0.0.1:1".into();
    assert!(
        invalid.validate().is_err(),
        "plaintext loopback platform endpoint"
    );
    invalid = common.clone();
    invalid.platform_endpoint = "https://user:secret@example.invalid".into();
    assert!(invalid.validate().is_err());
    let indexer = IndexerConfig {
        common,
        slots: 0,
        max_build_memory_bytes: 1024,
        renewal_ms: 0,
        git_timeout_ms: 0,
        git_ca_bundle: None,
        max_pending_results: 0,
        repository_cache: None,
    };
    assert!(indexer.validate().is_err());
    for ms in [0, 1, 60001, u32::MAX] {
        assert!(interval(ms).is_err());
    }
}
