//! Claimed assignment validation: the lease, clone source and credential, extraction policy and output target of a
//! build, turned into the build options of its attempt.
use super::Indexer;
use anyhow::{Result, ensure};
use corfedo_indexer::{BuildOptions, ExclusionPolicy};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use std::time::Duration;

pub(super) struct Assignment {
    pub(super) wire: p::BuildAssignment,
    pub(super) content: ContentIdentity,
    pub(super) options: BuildOptions,
    pub(super) expiry: tokio::time::Instant,
    pub(super) credential_expiry: Option<tokio::time::Instant>,
}

impl Indexer {
    pub(super) fn validate(&self, wire: p::BuildAssignment) -> Result<Assignment> {
        let content: ContentIdentity = wire
            .content
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("content"))?
            .try_into()?;

        // The lease must outlast two renewal intervals.
        let lease = wire
            .lease
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("lease"))?;
        let _: BuildLease = lease.try_into()?;
        let duration = self
            .clock
            .remaining(lease.expires_at.as_ref().expect("validated lease"))?;
        ensure!(
            duration > Duration::from_millis(u64::from(self.config.renewal_ms) * 2),
            "lease too short"
        );

        // The clone URL carries no credentials, query or fragment, and the fetch ref cannot be read
        // as a Git option.
        let clone = wire
            .clone_configuration
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("clone"))?;
        let url = url::Url::parse(&clone.url)?;
        ensure!(
            matches!(url.scheme(), "https" | "file")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "clone URL"
        );
        ensure!(
            clone.fetch_ref.as_ref().is_none_or(|r| !r.is_empty()
                && r.len() <= 1024
                && !r.starts_with('-')
                && !r.chars().any(char::is_control)),
            "fetch hint"
        );

        // A clone credential is HTTP basic over HTTPS only.
        let credential_expiry = match &clone.credential {
            None => None,
            Some(credential) => {
                let Some(p::clone_credential::Method::HttpBasic(basic)) = &credential.method else {
                    anyhow::bail!("credential method");
                };
                let valid = |value: &str, max: usize| {
                    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
                };
                ensure!(
                    url.scheme() == "https"
                        && valid(&basic.username, 256)
                        && valid(&basic.password, 4096),
                    "credential value"
                );
                // Without an expiry the credential is bounded by the lease fence alone.
                match &credential.expires_at {
                    Some(at) => Some(tokio::time::Instant::now() + self.clock.remaining(at)?),
                    None => None,
                }
            }
        };

        // Extraction policy: byte limits, budgets, thresholds and patterns.
        let policy = wire
            .policy
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("extraction policy"))?;
        ensure!(
            (1..=corfedo_indexer::MAX_PARTITION_BYTES as u64).contains(&policy.max_partition_bytes)
                && (1..=corfedo_indexer::MAX_BUILD_FILE_BYTES as u64)
                    .contains(&policy.max_file_bytes)
                && policy.max_file_bytes <= policy.max_partition_bytes
                && (1..=corfedo_indexer::MAX_DEPENDENCY_FILE_BYTES as u64)
                    .contains(&policy.max_dependency_file_bytes),
            "extraction byte limits"
        );
        ensure!(
            policy.identifier_budget_per_module <= 262_144
                && policy.import_budget_per_module <= 262_144,
            "evidence budgets"
        );
        ensure!(
            policy.dense_min_file_bytes <= corfedo_indexer::MAX_BUILD_FILE_BYTES as u64
                && policy.dense_long_line_bytes <= corfedo_indexer::MAX_BUILD_FILE_BYTES as u64
                && policy.dense_long_line_percent <= 100
                && policy.dense_encoded_percent <= 100,
            "dense file thresholds"
        );
        ensure!(
            policy.base_excludes.len()
                + policy.exclude_overrides.len()
                + policy.include_overrides.len()
                + policy.stored_patterns.len()
                <= 1024,
            "exclusion capacity"
        );
        for pattern in policy
            .base_excludes
            .iter()
            .chain(&policy.exclude_overrides)
            .chain(&policy.include_overrides)
            .chain(&policy.stored_patterns)
        {
            ensure!(pattern.len() <= 4096, "exclusion length");
            globset::Glob::new(pattern)?;
        }

        // Repository name, output backend and credential fingerprint key.
        ensure!(
            corfedo_discovery::index::check_repository_name(&wire.repository_name).is_ok(),
            "repository name"
        );
        ensure!(
            wire.max_output_bytes > 0 && self.stores.contains_key(&wire.output_backend),
            "output backend"
        );
        let fingerprint_key: [u8; 32] = wire
            .credential_fingerprint_key
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("credential fingerprint key"))?;

        let options = BuildOptions {
            content: content.clone(),
            committed_at: 0,
            output: Default::default(),
            backend: wire.output_backend.clone(),
            key_prefix: StorageKey::new(wire.output_key_prefix.clone())?,
            exclusions: ExclusionPolicy {
                base_excludes: policy.base_excludes.clone(),
                excludes: policy.exclude_overrides.clone(),
                includes: policy.include_overrides.clone(),
                stored: policy.stored_patterns.clone(),
                include_dependency_files: policy.include_dependency_files,
                max_file_bytes: policy.max_file_bytes,
                max_dependency_file_bytes: policy.max_dependency_file_bytes,
                dense_min_file_bytes: policy.dense_min_file_bytes,
                dense_long_line_bytes: policy.dense_long_line_bytes,
                dense_long_line_percent: policy.dense_long_line_percent,
                dense_encoded_percent: policy.dense_encoded_percent,
            },
            partition_bytes: policy.max_partition_bytes as usize,
            repository_name: wire.repository_name.clone(),
            evidence_budget: corfedo_module_extract::EvidenceBudget {
                identifiers: policy.identifier_budget_per_module as usize,
                imports: policy.import_budget_per_module as usize,
                ..Default::default()
            },
            dependencies: policy.dependencies_enabled,
            credentials: corfedo_indexer::credentials::CredentialPolicy {
                mask: policy.mask_credentials,
                fingerprint_key: corfedo_indexer::credentials::FingerprintKey::new(fingerprint_key),
            },
        };

        Ok(Assignment {
            wire,
            content,
            options,
            expiry: tokio::time::Instant::now() + duration,
            credential_expiry,
        })
    }
}
