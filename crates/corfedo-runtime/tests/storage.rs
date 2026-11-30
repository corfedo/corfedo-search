#[path = "../../../tests/support/artifacts.rs"]
mod artifacts;
use corfedo_model::WorkCancellation;
use corfedo_runtime::{StorageConfig, storage::factory};
#[tokio::test]
async fn local_factory_cancellation_preserves_immutable_objects() {
    let root = tempfile::tempdir().unwrap();
    let stores = factory(&[StorageConfig::Local {
        backend: "local".into(),
        root: root.path().join("objects"),
    }])
    .await
    .unwrap();
    let source = root.path().join("source");
    std::fs::write(&source, b"immutable").unwrap();
    let reference = artifacts::reference(b"immutable", "local", "a.corfedo");
    let cancel = WorkCancellation::default();
    cancel.cancel();
    assert!(matches!(
        stores["local"]
            .publish_cancellable(&source, &reference, cancel.clone())
            .await,
        Err(corfedo_storage::StorageError::Cancelled)
    ));
    assert!(
        stores["local"]
            .head(reference.location().key())
            .await
            .is_err()
    );
    stores["local"].publish(&source, &reference).await.unwrap();
    let dest = root.path().join("dest");
    assert!(matches!(
        stores["local"]
            .download_cancellable(&reference, &dest, cancel)
            .await,
        Err(corfedo_storage::StorageError::Cancelled)
    ));
    assert!(!dest.exists());
}

#[cfg(feature = "s3")]
#[allow(dead_code)]
#[path = "../../corfedo-storage/tests/support/s3.rs"]
mod s3;
#[cfg(feature = "s3")]
#[tokio::test]
async fn controlled_s3_factory_parity_and_cancellation() {
    let backend = s3::Backend::new();
    let root = tempfile::tempdir().unwrap();
    let secrets = root.path().join("credentials.json");
    std::fs::write(
        &secrets,
        br#"{"access_key":"dummy-key","secret_key":"dummy-secret","session_token":null}"#,
    )
    .unwrap();
    let stores = factory(&[StorageConfig::S3 {
        backend: "s3".into(),
        bucket: "corfedo-fixture".into(),
        prefix: "installation".into(),
        region: "test-region".into(),
        endpoint: Some(backend.endpoint.clone()),
        force_path_style: true,
        credentials_file: Some(secrets),
    }])
    .await
    .unwrap();
    let source = root.path().join("source");
    std::fs::write(&source, b"immutable").unwrap();
    let reference = artifacts::reference(b"immutable", "s3", "a.corfedo");
    let cancel = WorkCancellation::default();
    cancel.cancel();
    assert!(matches!(
        stores["s3"]
            .publish_cancellable(&source, &reference, cancel)
            .await,
        Err(corfedo_storage::StorageError::Cancelled)
    ));
    assert!(backend.objects.lock().unwrap().is_empty());
    stores["s3"].publish(&source, &reference).await.unwrap();
    stores["s3"].publish(&source, &reference).await.unwrap();
    // The configured prefix places the namespace's keys below it.
    assert!(
        backend
            .objects
            .lock()
            .unwrap()
            .contains_key("/corfedo-fixture/installation/a.corfedo")
    );
    let dest = root.path().join("download");
    stores["s3"].download(&reference, &dest).await.unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), b"immutable");
}
