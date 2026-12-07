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
/// Modules of one module ranking list, at most: a node's `RankModules` candidates, the cut a
/// caller keeps of them, and a search request's supplied `module_ranking`.
pub const MAX_RANKED_MODULES: usize = corfedo_discovery::MODULE_DEPTH;
/// The ranking revision a node's statistics parts name; `RankModules` sums only parts of its own
/// revision.
pub const MODULE_RANKING_REVISION: u32 = corfedo_discovery::RANKING_REVISION;
pub mod mapping;
pub mod parts;

pub mod serving;

/// Implemented role-specific wire versions; artifact formats are independent.
pub const INDEXER_PROTOCOL_VERSIONS: &[u32] = &[1];
/// Search version 2 is version 1 with the `ModuleStatistics` and `RankModules` calls and a
/// search's supplied `module_ranking`, which a node of version 1 ignores. A node lists both; the
/// version Control selects does not change what it serves.
pub const SEARCH_PROTOCOL_VERSIONS: &[u32] = &[1, 2];
