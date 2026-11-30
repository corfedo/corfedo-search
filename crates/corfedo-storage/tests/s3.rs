#![cfg(feature = "s3")]
#[path = "support/s3.rs"]
mod fixture;
#[path = "../../../tests/support/artifacts.rs"]
mod support;
use corfedo_model::StorageKey;
use corfedo_storage::*;
#[tokio::test]
async fn controlled_s3_local_parity_and_immutable_publication() {
    let backend = fixture::Backend::new();
    let s3 = S3Storage::new("s3", backend.client(), "corfedo-fixture").unwrap();
    let local_root = tempfile::tempdir().unwrap();
    let local = LocalFs::new("local", local_root.path()).unwrap();
    let work = tempfile::tempdir().unwrap();
    let bytes = vec![42; 256 * 1024];
    let src = work.path().join("source");
    std::fs::write(&src, &bytes).unwrap();
    for store in [&local as &dyn ArtifactStorage, &s3 as &dyn ArtifactStorage] {
        let r = support::reference(&bytes, store.backend(), "folder/file with spaces.corfedo");
        store.publish(&src, &r).await.unwrap();
        store.publish(&src, &r).await.unwrap();
        assert_eq!(
            store.head(r.location().key()).await.unwrap().size,
            bytes.len() as u64
        );
        let dest = work.path().join(store.backend());
        store.download(&r, &dest).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
        let changed = support::reference(
            b"changed",
            store.backend(),
            "folder/file with spaces.corfedo",
        );
        let changed_src = work.path().join("changed");
        std::fs::write(&changed_src, b"changed").unwrap();
        assert!(matches!(
            store.publish(&changed_src, &changed).await,
            Err(StorageError::Conflict)
        ));
        let key = StorageKey::new("missing".into()).unwrap();
        assert!(matches!(
            store.head(&key).await,
            Err(StorageError::NotFound)
        ));
        store.delete(&key).await.unwrap();
        store.delete(r.location().key()).await.unwrap();
        assert!(matches!(
            store.head(r.location().key()).await,
            Err(StorageError::NotFound)
        ));
    }
}

#[tokio::test]
async fn s3_transport_publication_and_checksum_failures_are_explicit() {
    let backend = fixture::Backend::new();
    let store = S3Storage::new("s3", backend.client(), "corfedo-fixture").unwrap();
    let work = tempfile::tempdir().unwrap();
    let src = work.path().join("source");
    std::fs::write(&src, b"expected").unwrap();
    let r = support::reference(b"expected", "s3", "a.corfedo");
    backend
        .fail_next
        .store(500, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        store.publish(&src, &r).await,
        Err(StorageError::Retryable(_))
    ));
    assert!(backend.objects.lock().unwrap().is_empty());
    assert_eq!(
        backend.fail_next.load(std::sync::atomic::Ordering::Acquire),
        0
    );
    store.publish(&src, &r).await.unwrap();
    backend
        .objects
        .lock()
        .unwrap()
        .insert("/corfedo-fixture/a.corfedo".into(), b"wrong___".to_vec());
    let dest = work.path().join("dest");
    std::fs::write(&dest, b"keep").unwrap();
    assert!(matches!(
        store.download(&r, &dest).await,
        Err(StorageError::Invalid(_))
    ));
    assert_eq!(std::fs::read(dest).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 2);
}

#[test]
fn s3_factory_validates_bucket_and_backend() {
    let backend = fixture::Backend::new();
    for bucket in ["", "ABCD", "bad/bucket", "bad..bucket"] {
        assert!(S3Storage::new("s3", backend.client(), bucket).is_err());
    }
    assert!(S3Storage::new("bad/name", backend.client(), "valid-bucket").is_err());
}

#[tokio::test]
async fn a_prefix_places_keys_below_it_and_must_be_a_relative_path() {
    let backend = fixture::Backend::new();
    for prefix in ["trailing/", "/leading", "a//b", "../up", "back\\slash"] {
        assert!(
            S3Storage::new("s3", backend.client(), "corfedo-fixture")
                .unwrap()
                .with_prefix(prefix)
                .is_err()
        );
    }
    let store = S3Storage::new("s3", backend.client(), "corfedo-fixture")
        .unwrap()
        .with_prefix("installations/a")
        .unwrap();
    let work = tempfile::tempdir().unwrap();
    let src = work.path().join("source");
    std::fs::write(&src, b"bytes").unwrap();
    let r = support::reference(b"bytes", "s3", "attempts/k.corfedo");
    store.publish(&src, &r).await.unwrap();
    assert_eq!(
        backend
            .objects
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        ["/corfedo-fixture/installations/a/attempts/k.corfedo"]
    );
    assert_eq!(store.head(r.location().key()).await.unwrap().size, 5);
    let dest = work.path().join("dest");
    store.download(&r, &dest).await.unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), b"bytes");
}

/// The same behaviour against a real S3-compatible server named by `CORFEDO_TEST_S3_ENDPOINT`, `_ACCESS_KEY`, `_SECRET_KEY` and
/// optionally `_REGION`; the platform's storage suite reads the same variables. Without them the test returns at once.
#[tokio::test]
async fn a_real_s3_server_enforces_conditional_creation_and_checksums() {
    let Ok(endpoint) = std::env::var("CORFEDO_TEST_S3_ENDPOINT") else {
        return;
    };
    let region = std::env::var("CORFEDO_TEST_S3_REGION").unwrap_or_else(|_| "us-east-1".into());
    let config = aws_sdk_s3::config::Builder::new()
        .behavior_version_latest()
        .region(aws_sdk_s3::config::Region::new(region))
        .credentials_provider(aws_sdk_s3::config::Credentials::new(
            std::env::var("CORFEDO_TEST_S3_ACCESS_KEY").unwrap(),
            std::env::var("CORFEDO_TEST_S3_SECRET_KEY").unwrap(),
            None,
            None,
            "test",
        ))
        .endpoint_url(endpoint)
        .force_path_style(true)
        .build();
    let client = aws_sdk_s3::Client::from_conf(config);
    let bucket = format!("corfedo-engine-{}", uuid::Uuid::new_v4().simple());
    client.create_bucket().bucket(&bucket).send().await.unwrap();
    let store = S3Storage::new("shared", client.clone(), bucket.clone())
        .unwrap()
        .with_prefix("installation")
        .unwrap();
    let work = tempfile::tempdir().unwrap();
    let bytes = vec![7u8; 3 * 1024 * 1024 + 17];
    let src = work.path().join("source");
    std::fs::write(&src, &bytes).unwrap();
    let r = support::reference(&bytes, "shared", "attempts/t/r/b/1/n/shard-0");
    store.publish(&src, &r).await.unwrap();
    store.publish(&src, &r).await.unwrap();
    let stored = client
        .head_object()
        .bucket(&bucket)
        .key("installation/attempts/t/r/b/1/n/shard-0")
        .checksum_mode(aws_sdk_s3::types::ChecksumMode::Enabled)
        .send()
        .await
        .unwrap();
    assert_eq!(stored.content_length(), Some(bytes.len() as i64));
    assert!(stored.checksum_sha256().is_some());
    assert_eq!(
        store.head(r.location().key()).await.unwrap().size,
        bytes.len() as u64
    );
    let dest = work.path().join("dest");
    store.download(&r, &dest).await.unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    let changed_src = work.path().join("changed");
    std::fs::write(&changed_src, b"changed").unwrap();
    let changed = support::reference(b"changed", "shared", "attempts/t/r/b/1/n/shard-0");
    assert!(matches!(
        store.publish(&changed_src, &changed).await,
        Err(StorageError::Conflict)
    ));
    let missing = StorageKey::new("attempts/missing".into()).unwrap();
    assert!(matches!(
        store.head(&missing).await,
        Err(StorageError::NotFound)
    ));
}
