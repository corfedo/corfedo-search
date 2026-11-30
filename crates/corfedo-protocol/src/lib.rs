//! Internal engine transport and explicit boundary mappings.
//! Core libraries consume domain models; generated messages are adapter inputs.
pub mod engine {
    tonic::include_proto!("corfedo.engine.v1");

    impl std::fmt::Debug for HttpBasicCredential {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("HttpBasicCredential { [redacted] }")
        }
    }
    impl std::fmt::Debug for BuildAssignment {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("BuildAssignment")
                .field("content", &self.content)
                .field("lease", &self.lease)
                .field("clone_configuration", &self.clone_configuration)
                .field("policy", &self.policy)
                .field("repository_name", &self.repository_name)
                .field("output_backend", &self.output_backend)
                .field("output_key_prefix", &self.output_key_prefix)
                .field("max_output_bytes", &self.max_output_bytes)
                .field("credential_fingerprint_key", &"[redacted]")
                .finish()
        }
    }
}
pub const FILE_DESCRIPTOR_SET: &[u8] = tonic::include_file_descriptor_set!("corfedo_engine_v1");
/// Maximum encoded gRPC message size for engine adapters. Apply this explicitly
/// to generated clients/servers in runtime composition.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub mod mapping;
pub mod parts;

pub mod serving;

/// Implemented role-specific wire versions; artifact formats are independent.
pub const INDEXER_PROTOCOL_VERSIONS: &[u32] = &[1];
pub const SEARCH_PROTOCOL_VERSIONS: &[u32] = &[1];
