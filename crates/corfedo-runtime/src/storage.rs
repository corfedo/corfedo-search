use crate::StorageConfig;
use corfedo_storage::{ArtifactStorage, LocalFs};
use std::{collections::BTreeMap, sync::Arc};
pub type Stores = BTreeMap<String, Arc<dyn ArtifactStorage>>;
pub async fn factory(config: &[StorageConfig]) -> anyhow::Result<Stores> {
    let mut stores = Stores::new();
    for c in config {
        let storage: Arc<dyn ArtifactStorage> = match c {
            StorageConfig::Local { backend, root } => {
                let backend = backend.clone();
                let root = root.clone();
                Arc::new(tokio::task::spawn_blocking(move || LocalFs::new(backend, &root)).await??)
            }
            StorageConfig::S3 { .. } => s3(c).await?,
        };
        anyhow::ensure!(
            stores.insert(c.backend().to_owned(), storage).is_none(),
            "duplicate storage backend"
        );
    }
    Ok(stores)
}

#[cfg(not(feature = "s3"))]
async fn s3(_: &StorageConfig) -> anyhow::Result<Arc<dyn ArtifactStorage>> {
    anyhow::bail!("S3 feature required")
}

#[cfg(feature = "s3")]
async fn s3(config: &StorageConfig) -> anyhow::Result<Arc<dyn ArtifactStorage>> {
    use aws_sdk_s3::{
        Client,
        config::{BehaviorVersion, Credentials, Region},
    };

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Secrets {
        access_key: String,
        secret_key: String,
        session_token: Option<String>,
    }
    let StorageConfig::S3 {
        backend,
        bucket,
        prefix,
        region,
        endpoint,
        force_path_style,
        credentials_file,
    } = config
    else {
        unreachable!()
    };
    // Metadata calls are bounded here; transfers set their own limit from the object size.
    let mut conf = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new(region.clone()))
        .force_path_style(*force_path_style)
        .retry_config(aws_sdk_s3::config::retry::RetryConfig::standard().with_max_attempts(3))
        .timeout_config(
            aws_sdk_s3::config::timeout::TimeoutConfig::builder()
                .operation_timeout(std::time::Duration::from_secs(30))
                .operation_attempt_timeout(std::time::Duration::from_secs(10))
                .connect_timeout(std::time::Duration::from_secs(3))
                .read_timeout(std::time::Duration::from_secs(10))
                .build(),
        );
    if let Some(endpoint) = endpoint {
        conf = conf.endpoint_url(endpoint);
    }
    conf = match credentials_file {
        Some(file) => {
            let file = file.clone();
            let s = tokio::task::spawn_blocking(move || -> anyhow::Result<Secrets> {
                anyhow::ensure!(
                    std::fs::metadata(&file)?.len() <= 1024 * 1024,
                    "S3 credentials size"
                );
                Ok(serde_json::from_slice(&std::fs::read(&file)?)?)
            })
            .await??;
            anyhow::ensure!(
                !s.access_key.is_empty() && !s.secret_key.is_empty(),
                "S3 credentials"
            );
            conf.credentials_provider(Credentials::new(
                s.access_key,
                s.secret_key,
                s.session_token,
                None,
                "corfedo-config",
            ))
        }
        None => conf.credentials_provider(
            aws_config::default_provider::credentials::DefaultCredentialsChain::builder()
                .region(Region::new(region.clone()))
                .build()
                .await,
        ),
    };
    Ok(Arc::new(
        corfedo_storage::S3Storage::new(
            backend.clone(),
            Client::from_conf(conf.build()),
            bucket.clone(),
        )?
        .with_prefix(prefix)?,
    ))
}
