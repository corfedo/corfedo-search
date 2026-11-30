#[path = "../../../tests/runtime/mod.rs"]
mod support;
use corfedo_host::indexer::git::{BasicCredential, GitCheckout, GitOptions};
use corfedo_model::SourceRevision;
use serde_json::{Value, json};
use std::{
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "corfedo-https-fixture-token";
// Bitbucket API tokens and Gitea use account names or emails; the indexer passes any username through unchanged.
const USERNAME: &str = "fixture account@example.com";

fn basic(password: &str) -> Option<BasicCredential<'_>> {
    Some(BasicCredential {
        username: USERNAME,
        password,
    })
}

fn clone_credential(
    password: &str,
    expires_at: Option<prost_types::Timestamp>,
) -> Option<corfedo_protocol::engine::CloneCredential> {
    use corfedo_protocol::engine as p;
    Some(p::CloneCredential {
        method: Some(p::clone_credential::Method::HttpBasic(
            p::HttpBasicCredential {
                username: USERNAME.into(),
                password: password.into(),
            },
        )),
        expires_at,
    })
}

struct HttpsGit {
    child: Child,
    url: String,
    certificate: PathBuf,
    policy: PathBuf,
    events: PathBuf,
    stderr: PathBuf,
}

impl Drop for HttpsGit {
    fn drop(&mut self) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(self.child.id() as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let _ = self.child.wait();
    }
}

impl HttpsGit {
    async fn start(root: &Path) -> (Self, SourceRevision) {
        let (_, exact, _) = support::git_fixture(root);
        let repository = root.join("private.git");
        let cloned = Command::new("git")
            .args(["clone", "--quiet", "--bare"])
            .arg(root.join("git"))
            .arg(&repository)
            .output()
            .unwrap();
        assert!(cloned.status.success(), "real Git bare clone");
        let config = root.join("tls.cnf");
        std::fs::write(&config, "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=server\n[dn]\nCN=localhost\n[server]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,digitalSignature,keyEncipherment,keyCertSign\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost\n").unwrap();
        let certificate = root.join("fixture-ca.pem");
        let key = root.join("fixture-key.pem");
        let tls = Command::new("openssl")
            .args([
                "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            ])
            .arg("-config")
            .arg(config)
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&certificate)
            .output()
            .expect("OpenSSL is required for the local HTTPS integration fixture");
        assert!(tls.status.success(), "generate fixture TLS certificate");
        let policy = root.join("credential-policy.json");
        let events = root.join("https-events.jsonl");
        let ready = root.join("https-port");
        let stderr = root.join("https-stderr");
        let expires_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 300;
        std::fs::write(
            &policy,
            json!({"username":USERNAME,"token":TOKEN,"expires_at":expires_at}).to_string(),
        )
        .unwrap();
        let child = Command::new("python3")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/runtime/fixtures/git_https.py"),
            )
            .args([root, &certificate, &key, &policy, &ready, &events])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .process_group(0)
            .spawn()
            .expect("Python 3 is required for the local HTTPS integration fixture");
        let mut server = Self {
            child,
            url: String::new(),
            certificate,
            policy,
            events,
            stderr,
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(port) = std::fs::read_to_string(&ready) {
                    let port: u16 = port.parse().unwrap();
                    server.url = format!("https://localhost:{port}/private.git");
                    break;
                }
                assert!(
                    server.child.try_wait().unwrap().is_none(),
                    "HTTPS fixture exited: {}",
                    server.diagnostics()
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|error| panic!("HTTPS fixture startup: {error}; {}", server.diagnostics()));
        (server, SourceRevision::new(exact).unwrap())
    }

    fn diagnostics(&self) -> String {
        std::fs::read_to_string(&self.stderr).unwrap()
    }

    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.events)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn options(&self) -> GitOptions<'_> {
        GitOptions {
            timeout: Duration::from_secs(20),
            ca_bundle: Some(&self.certificate),
        }
    }
}

#[tokio::test]
async fn real_authenticated_https_fetch_verifies_tls_credentials_expiry_and_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let (server, revision) = HttpsGit::start(root.path()).await;
    let cancel = CancellationToken::new();
    for name in ["ordinary", "with spaces", "with'quote"] {
        let work = root.path().join(name);
        std::fs::create_dir(&work).unwrap();
        let checkout = GitCheckout::acquire(
            &work,
            &server.url,
            None,
            &revision,
            basic(TOKEN),
            server.options(),
            &cancel,
        )
        .await
        .unwrap_or_else(|error| panic!("HTTPS acquisition: {error:#}; {}", server.diagnostics()));
        assert!(
            std::fs::read_to_string(checkout.root().join("lib.rs"))
                .unwrap()
                .contains("exact_revision")
        );
        let config = std::fs::read_to_string(checkout.root().join(".git/config")).unwrap();
        assert!(
            !config.contains(TOKEN) && !config.contains("remote") && !config.contains("credential")
        );
        let workspace = checkout.root().parent().unwrap().to_owned();
        assert!(!workspace.join("credential").exists());
        assert!(!workspace.join("credential-helper").exists());
        checkout.close().await.unwrap();
        assert_eq!(std::fs::read_dir(work).unwrap().count(), 0);
    }
    let events = server.events();
    assert!(events.iter().any(|e| e["auth"] == "challenge"));
    assert!(
        events
            .iter()
            .any(|e| e["auth"] == "accepted" && e["method"] == "GET")
    );
    assert!(
        events
            .iter()
            .any(|e| e["auth"] == "accepted" && e["method"] == "POST")
    );

    let work = root.path().join("failures");
    std::fs::create_dir(&work).unwrap();
    // Omitting the explicit fixture CA must fail before any HTTP/authentication request.
    let before = server.events().len();
    let error = GitCheckout::acquire(
        &work,
        &server.url,
        None,
        &revision,
        basic(TOKEN),
        Duration::from_secs(20).into(),
        &cancel,
    )
    .await
    .err()
    .expect("untrusted certificate must fail");
    assert!(!format!("{error:#}").contains(TOKEN));
    assert_eq!(server.events().len(), before);
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    let wrong_host = server.url.replace("localhost", "127.0.0.1");
    assert!(
        GitCheckout::acquire(
            &work,
            &wrong_host,
            None,
            &revision,
            basic(TOKEN),
            server.options(),
            &cancel,
        )
        .await
        .is_err()
    );
    assert_eq!(server.events().len(), before);
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    let before = server.events().len();
    assert!(
        GitCheckout::acquire(
            &work,
            &server.url,
            None,
            &revision,
            None,
            server.options(),
            &cancel,
        )
        .await
        .is_err()
    );
    let absent = server.events();
    assert!(absent.len() > before);
    assert!(
        absent[before..]
            .iter()
            .all(|event| event["auth"] == "challenge")
    );
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    let wrong = "corfedo-incorrect-fixture-token";
    let error = GitCheckout::acquire(
        &work,
        &server.url,
        None,
        &revision,
        basic(wrong),
        server.options(),
        &cancel,
    )
    .await
    .err()
    .expect("incorrect token must fail");
    assert!(!format!("{error:#}").contains(wrong));
    assert!(server.events().iter().any(|e| e["auth"] == "rejected"));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    let before = server.events().len();
    let error = GitCheckout::acquire(
        &work,
        &server.url,
        None,
        &revision,
        Some(BasicCredential {
            username: "x-access-token",
            password: TOKEN,
        }),
        server.options(),
        &cancel,
    )
    .await
    .err()
    .expect("a correct password with another username must fail");
    assert!(!format!("{error:#}").contains(TOKEN));
    assert!(
        server.events()[before..]
            .iter()
            .any(|e| e["auth"] == "rejected")
    );
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);

    std::fs::write(
        &server.policy,
        json!({"username":USERNAME,"token":TOKEN,"expires_at":0}).to_string(),
    )
    .unwrap();
    let error = GitCheckout::acquire(
        &work,
        &server.url,
        None,
        &revision,
        basic(TOKEN),
        server.options(),
        &cancel,
    )
    .await
    .err()
    .expect("expired token must fail");
    assert!(!format!("{error:#}").contains(TOKEN));
    assert!(server.events().iter().any(|e| e["auth"] == "expired"));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    assert!(!server.diagnostics().contains(TOKEN));
}

#[tokio::test]
async fn cached_https_fetch_checks_the_credential_on_every_build_and_stores_none() {
    let root = tempfile::tempdir().unwrap();
    let (server, revision) = HttpsGit::start(root.path()).await;
    let cancel = CancellationToken::new();
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let entry = root.path().join("repos/42");
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    let checkout = GitCheckout::acquire_cached(
        &work,
        &entry,
        &server.url,
        None,
        &revision,
        basic(TOKEN),
        server.options(),
        &cancel,
    )
    .await
    .unwrap_or_else(|error| panic!("HTTPS acquisition: {error:#}; {}", server.diagnostics()));
    assert!(checkout.cached());
    let workspace = checkout.root().parent().unwrap().to_owned();
    assert!(!workspace.join("credential").exists());
    assert!(!workspace.join("credential-helper").exists());
    checkout.close().await.unwrap();
    let config = std::fs::read_to_string(entry.join("config")).unwrap();
    assert!(
        !config.contains(TOKEN)
            && !config.contains(USERNAME)
            && !config.contains("remote")
            && !config.contains("credential")
    );

    // The revision is cached; the fetch still authenticates and a rejected credential fails the build.
    let wrong = "corfedo-incorrect-fixture-token";
    let before = server.events().len();
    let error = GitCheckout::acquire_cached(
        &work,
        &entry,
        &server.url,
        None,
        &revision,
        basic(wrong),
        server.options(),
        &cancel,
    )
    .await
    .err()
    .expect("incorrect token must fail on a cached revision");
    assert!(!format!("{error:#}").contains(wrong));
    assert!(
        server.events()[before..]
            .iter()
            .any(|e| e["auth"] == "rejected")
    );
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
}

#[tokio::test]
async fn indexer_private_https_assignment_publishes_exact_manifest_and_reports_fetch_failure() {
    use corfedo_host::indexer::Indexer;
    use corfedo_model::{ArtifactReference, BuildManifest};
    use corfedo_protocol::engine as p;
    use corfedo_storage::{ArtifactStorage, LocalFs};
    use std::{collections::BTreeMap, sync::Arc};
    use support::{Event, FakePlatform, assignment, event, expiry, indexer_config};

    let root = tempfile::tempdir().unwrap();
    let (https, revision) = HttpsGit::start(root.path()).await;
    let (platform, endpoint, mut events, platform_stop, platform_task) =
        FakePlatform::spawn().await;
    let mut config = indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.common.data_dir = root.path().join("indexer's private workspace");
    config.git_ca_bundle = Some(https.certificate.clone());
    config.slots = 1;
    let wrong = "corfedo-rejected-indexer-fixture-token";
    // The accepted credential has no expiry, so only the build lease bounds it.
    for (id, credential, expires_at) in [(901, TOKEN, None), (902, wrong, Some(expiry(60)))] {
        let mut request = assignment(https.url.clone(), revision.as_str(), id);
        let clone = request.clone_configuration.as_mut().unwrap();
        clone.credential = clone_credential(credential, expires_at);
        platform.assignments.lock().unwrap().push_back(request);
    }
    let local = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let stores = BTreeMap::from([("local".into(), local.clone() as Arc<dyn ArtifactStorage>)]);
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        stores,
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let first = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    let second = event(&mut events, |e| matches!(e, Event::Complete(_))).await;
    indexer.drain();
    task.await.unwrap().unwrap();
    let mut manifests = Vec::new();
    let mut failures = Vec::new();
    for completion in [first, second] {
        let Event::Complete(completion) = completion else {
            unreachable!()
        };
        let diagnostic = format!("{completion:?}");
        assert!(
            !diagnostic.contains(TOKEN)
                && !diagnostic.contains(wrong)
                && !diagnostic.contains(USERNAME)
        );
        match completion.outcome.unwrap() {
            p::complete_build_request::Outcome::Manifest(reference) => {
                manifests.push(ArtifactReference::try_from(&reference).unwrap());
            }
            p::complete_build_request::Outcome::Failure(failure) => {
                failures.push(failure.kind);
            }
        }
    }
    assert_eq!(failures, [p::BuildFailureKind::Fetch as i32]);
    assert_eq!(manifests.len(), 1);
    let target = root.path().join("downloaded-manifest.corfedo");
    local.download(&manifests[0], &target).await.unwrap();
    let manifest: BuildManifest =
        corfedo_shard::decode_dataset(&std::fs::read(target).unwrap(), &manifests[0]).unwrap();
    assert_eq!(manifest.content().revision, revision);
    assert_eq!(
        manifest.content().build,
        support::content(901, revision.as_str()).build
    );
    assert!(
        https
            .events()
            .iter()
            .any(|e| e["auth"] == "accepted" && e["method"] == "POST")
    );
    assert!(https.events().iter().any(|e| e["auth"] == "rejected"));
    assert_eq!(
        std::fs::read_dir(config.common.data_dir.join("work"))
            .unwrap()
            .count(),
        0
    );
    platform_stop.cancel();
    platform_task.await.unwrap();
}

#[tokio::test]
async fn cancellation_during_authenticated_https_upload_joins_git_and_cleans_workspace() {
    let root = tempfile::tempdir().unwrap();
    let (server, revision) = HttpsGit::start(root.path()).await;
    let gate = root.path().join("pause-upload");
    let started = root.path().join("upload-started");
    std::fs::write(&gate, b"").unwrap();
    let expires_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 300;
    std::fs::write(
        &server.policy,
        json!({
            "username":USERNAME, "token":TOKEN, "expires_at":expires_at,
            "pause_upload":gate, "upload_started":started,
        })
        .to_string(),
    )
    .unwrap();
    let work = root.path().join("cancelled HTTPS work");
    std::fs::create_dir(&work).unwrap();
    let signal = CancellationToken::new();
    let cancel = signal.clone();
    let path = work.clone();
    let url = server.url.clone();
    let certificate = server.certificate.clone();
    let fetch = tokio::spawn(async move {
        GitCheckout::acquire(
            &path,
            &url,
            None,
            &revision,
            basic(TOKEN),
            GitOptions {
                timeout: Duration::from_secs(20),
                ca_bundle: Some(&certificate),
            },
            &cancel,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !started.exists() {
            assert!(
                !fetch.is_finished(),
                "fetch ended before authenticated upload"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("authenticated upload watchdog");
    signal.cancel();
    let error = tokio::time::timeout(Duration::from_secs(5), fetch)
        .await
        .expect("Git cancellation watchdog")
        .unwrap()
        .err()
        .expect("cancelled fetch");
    assert!(!format!("{error:#}").contains(TOKEN));
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    assert!(
        server
            .events()
            .iter()
            .any(|e| e["method"] == "POST" && e["auth"] == "accepted")
    );
    std::fs::remove_file(gate).unwrap();
}

#[tokio::test]
async fn credential_expiry_after_upload_does_not_end_reporting_renewal() {
    use corfedo_host::indexer::Indexer;
    use corfedo_protocol::engine as p;
    use corfedo_storage::{ArtifactStorage, LocalFs};
    use std::{
        collections::BTreeMap,
        sync::{Arc, atomic::Ordering},
    };
    use support::{Event, FakePlatform, event};
    let root = tempfile::tempdir().unwrap();
    let (git, revision) = HttpsGit::start(root.path()).await;
    let (fake, endpoint, mut events, server_stop, server) = FakePlatform::spawn().await;
    let mut config = support::indexer_config(root.path());
    config.common.platform_endpoint = endpoint;
    config.slots = 1;
    config.git_ca_bundle = Some(git.certificate.clone());
    let mut assignment = support::assignment(git.url.clone(), revision.as_str(), 96);
    let clone = assignment.clone_configuration.as_mut().unwrap();
    clone.credential = clone_credential(TOKEN, Some(support::expiry(3)));
    fake.receipt_mode.store(true, Ordering::SeqCst);
    fake.transient_complete.store(true, Ordering::SeqCst);
    fake.assignments.lock().unwrap().push_back(assignment);
    let storage = Arc::new(LocalFs::new("local", &root.path().join("objects")).unwrap());
    let indexer = Indexer::open(
        config.clone(),
        support::platform(
            &config.common,
            corfedo_runtime::identity::EngineRole::Indexer,
        ),
        BTreeMap::from([("local".into(), storage as Arc<dyn ArtifactStorage>)]),
    )
    .unwrap();
    let task = tokio::spawn(indexer.clone().run(CancellationToken::new()));
    let Event::Complete(first) = event(&mut events, |e| matches!(e, Event::Complete(_))).await
    else {
        unreachable!()
    };
    assert!(matches!(
        first.outcome,
        Some(p::complete_build_request::Outcome::Manifest(_))
    ));
    let requests = git.events().len();
    tokio::time::sleep(Duration::from_secs(3)).await;
    while events.try_recv().is_ok() {}
    event(&mut events, |e| matches!(e, Event::Renew(_))).await;
    assert_eq!(indexer.activity().occupied_slots, 1);
    assert_eq!(
        indexer.activity().active_builds[0].phase,
        p::BuildPhase::Reporting as i32
    );
    assert_eq!(
        git.events().len(),
        requests,
        "reporting performs no credential-using work"
    );
    fake.transient_complete.store(false, Ordering::SeqCst);
    indexer.drain();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(indexer.finished_builds(), (0, 0));
    server_stop.cancel();
    server.await.unwrap();
}
