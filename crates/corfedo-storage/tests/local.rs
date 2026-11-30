#[path = "../../../tests/support/artifacts.rs"]
mod support;
use corfedo_model::*;
use corfedo_storage::*;
#[tokio::test]
async fn upload_then_download_round_trips() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    let bytes = b"hello-world";
    let src = work.path().join("source");
    std::fs::write(&src, bytes).unwrap();
    let r = support::reference(bytes, "local", "a/b/c.corfedo");
    storage.publish(&src, &r).await.unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    storage.publish(&src, &r).await.unwrap();
    assert_eq!(storage.head(r.location().key()).await.unwrap().size, 11);
    let dest = work.path().join("download");
    storage.download(&r, &dest).await.unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), bytes);
}

#[tokio::test]
async fn delete_missing_and_head_missing() {
    let root = tempfile::tempdir().unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    let key = StorageKey::new("missing.corfedo".into()).unwrap();
    storage.delete(&key).await.unwrap();
    assert!(matches!(
        storage.head(&key).await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn concurrent_publication_is_immutable_and_staging_is_unique() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    let bytes = vec![42; 128 * 1024];
    let src = work.path().join("source");
    std::fs::write(&src, &bytes).unwrap();
    let r = support::reference(&bytes, "local", "a.corfedo");
    let (a, b) = tokio::join!(storage.publish(&src, &r), storage.publish(&src, &r));
    a.unwrap();
    b.unwrap();
    let changed = support::reference(b"changed", "local", "a.corfedo");
    std::fs::write(&src, b"changed").unwrap();
    assert!(matches!(
        storage.publish(&src, &changed).await,
        Err(StorageError::Conflict)
    ));
    assert_eq!(std::fs::read(root.path().join("a.corfedo")).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn staging_is_created_in_the_key_directory() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    let bytes = b"staged-bytes";
    let r = support::reference(bytes, "local", "attempts/p/shard.corfedo");
    let fifo = work.path().join("source");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let publish = tokio::spawn({
        let (storage, fifo) = (storage.clone(), fifo.clone());
        async move { storage.publish(&fifo, &r).await }
    });
    // The publisher creates its staging file before it opens the source, so the open below
    // returns only once staging exists.
    let mut writer = tokio::task::spawn_blocking(move || {
        std::fs::OpenOptions::new().write(true).open(&fifo).unwrap()
    })
    .await
    .unwrap();
    let names = |path: std::path::PathBuf| -> Vec<String> {
        std::fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    let staged = names(root.path().join("attempts/p"));
    assert_eq!(staged.len(), 1);
    assert!(staged[0].starts_with(".corfedo-staging-"));
    assert_eq!(names(root.path().to_path_buf()), ["attempts"]);
    writer.write_all(bytes).unwrap();
    drop(writer);
    publish.await.unwrap().unwrap();
    assert_eq!(names(root.path().join("attempts/p")), ["shard.corfedo"]);
}

#[tokio::test]
async fn checksum_size_and_interrupted_publication_leave_no_objects() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    let src = work.path().join("source");
    let r = support::reference(b"expected", "local", "a.corfedo");
    for bad in [b"bad".as_slice(), b"expected but longer", b"differen"] {
        std::fs::write(&src, bad).unwrap();
        assert!(matches!(
            storage.publish(&src, &r).await,
            Err(StorageError::Invalid(_))
        ));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    struct Interrupted;
    impl std::io::Read for Interrupted {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "injected",
            ))
        }
    }
    assert!(copy_verified(Interrupted, std::io::sink(), &r).is_err());
}

#[tokio::test]
async fn invalid_download_does_not_replace_destination() {
    let root = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    std::fs::write(root.path().join("a.corfedo"), b"wrong___").unwrap();
    let dest = work.path().join("download");
    std::fs::write(&dest, b"keep").unwrap();
    let r = support::reference(b"expected", "local", "a.corfedo");
    assert!(storage.download(&r, &dest).await.is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_escape_is_denied_for_all_operations() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), b"secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
    let storage = LocalFs::new("local", root.path()).unwrap();
    let r = support::reference(b"secret", "local", "escape/secret");
    let src = work.path().join("source");
    std::fs::write(&src, b"secret").unwrap();
    assert!(storage.head(r.location().key()).await.is_err());
    assert!(storage.publish(&src, &r).await.is_err());
    assert!(
        storage
            .download(&r, &work.path().join("copy"))
            .await
            .is_err()
    );
    assert!(storage.delete(r.location().key()).await.is_err());
    assert_eq!(
        std::fs::read(outside.path().join("secret")).unwrap(),
        b"secret"
    );
}

#[test]
fn validated_factory_and_portable_keys() {
    let root = tempfile::tempdir().unwrap();
    assert!(LocalFs::new("invalid/name", root.path()).is_err());
    for key in ["../escape", "/escape", "a/../b", "a\\b", "c:a", "a//b"] {
        assert!(StorageKey::new(key.into()).is_err());
    }
}
