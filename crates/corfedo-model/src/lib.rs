//! Validated engine identities and immutable build outputs. No transport types.
mod artifact;
mod build;
mod cursor;
mod execution;
mod identity;
mod memory;
pub use artifact::*;
pub use build::*;
pub use cursor::*;
pub use execution::*;
pub use identity::*;
pub use memory::*;

/// Canonical tenant ACL resolved by the platform. Empty repositories deny all.
/// Repositories are sorted and unique; clones share them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadScope {
    tenant_id: TenantId,
    repositories: std::sync::Arc<[RepositoryId]>,
}

impl ReadScope {
    pub fn new(tenant_id: TenantId, repositories: impl IntoIterator<Item = RepositoryId>) -> Self {
        let mut repositories: Vec<_> = repositories.into_iter().collect();
        repositories.sort_unstable();
        repositories.dedup();
        Self {
            tenant_id,
            repositories: repositories.into(),
        }
    }

    pub fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    /// The repositories in ascending order.
    pub fn repositories(&self) -> &[RepositoryId] {
        &self.repositories
    }

    pub fn contains_repository(&self, repository: RepositoryId) -> bool {
        self.repositories.binary_search(&repository).is_ok()
    }

    pub fn contains(&self, content: &ContentIdentity) -> bool {
        self.tenant_id == content.tenant_id && self.contains_repository(content.repository_id)
    }
}
