#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::git::{BasicCredential, GitCheckout};
use std::time::Duration;
use support::*;
use tokio_util::sync::CancellationToken;
#[tokio::test]
async fn exact_commit_behind_moving_tip_and_no_persistent_remote_or_secrets() {
    let root = tempfile::tempdir().unwrap();
    let (url, exact, tip) = git_fixture(root.path());
    assert_ne!(exact, tip);
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let checkout = GitCheckout::acquire(
        &work,
        &url,
        None,
        &corfedo_model::SourceRevision::new(exact).unwrap(),
        Some(BasicCredential {
            username: "corfedo-private-fixture-user",
            password: "corfedo-private-fixture-token",
        }),
        Duration::from_secs(10).into(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        std::fs::read_to_string(checkout.root().join("lib.rs"))
            .unwrap()
            .contains("exact_revision")
    );
    assert_eq!(checkout.committed_at(), FIXTURE_COMMITTED_AT);
    let config = std::fs::read_to_string(checkout.root().join(".git/config")).unwrap();
    assert!(
        !config.contains("remote")
            && !config.contains("credential")
            && !config.contains("corfedo-private-fixture-token")
            && !config.contains("corfedo-private-fixture-user")
    );
    drop(checkout);
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
}

#[tokio::test]
async fn failed_cancelled_and_timed_out_git_clean_workspaces() {
    let root = tempfile::tempdir().unwrap();
    let (url, exact, _) = git_fixture(root.path());
    let revision = corfedo_model::SourceRevision::new(exact).unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    assert!(
        GitCheckout::acquire(
            &work,
            "file:///corfedo-missing-repository",
            None,
            &revision,
            None,
            Duration::from_secs(10).into(),
            &CancellationToken::new()
        )
        .await
        .is_err()
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        GitCheckout::acquire(
            &work,
            &url,
            None,
            &revision,
            None,
            Duration::from_secs(10).into(),
            &cancel
        )
        .await
        .is_err()
    );
    assert!(
        GitCheckout::acquire(
            &work,
            &url,
            None,
            &revision,
            None,
            Duration::ZERO.into(),
            &CancellationToken::new()
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
}

#[tokio::test]
async fn cancellation_kills_waits_and_cleans_a_running_git_process_group() {
    let root = tempfile::tempdir().unwrap();
    let (url, exact, _) = git_fixture(root.path());
    let fifo = root.path().join("git/.git/HEAD");
    std::fs::remove_file(&fifo).unwrap();
    nix::unistd::mkfifo(
        &fifo,
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let release = std::sync::Arc::new(std::sync::Barrier::new(2));
    let held = release.clone();
    let writer = tokio::task::spawn_blocking(move || {
        let _file = std::fs::OpenOptions::new().write(true).open(fifo).unwrap();
        let _ = entered_tx.send(());
        held.wait();
    });
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let path = work.clone();
    let task = tokio::spawn(async move {
        GitCheckout::acquire(
            &path,
            &url,
            None,
            &corfedo_model::SourceRevision::new(exact).unwrap(),
            None,
            Duration::from_secs(30).into(),
            &signal,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(30), entered_rx)
        .await
        .unwrap()
        .unwrap();
    cancel.cancel();
    assert!(
        tokio::time::timeout(Duration::from_secs(30), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    tokio::task::spawn_blocking(move || release.wait())
        .await
        .unwrap();
    writer.await.unwrap();
    assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
}
