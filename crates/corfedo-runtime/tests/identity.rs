#[path = "../../../tests/runtime/tls.rs"]
mod tls;
use corfedo_runtime::identity::{
    Credentials, EngineRole, IdentityFiles, SpiffeId, check_leaf, segment_valid,
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::path::Path;

fn leaf(path: &Path) -> anyhow::Result<corfedo_runtime::identity::Leaf> {
    let der = CertificateDer::pem_file_iter(path)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    check_leaf(&der)
}

fn files(dir: &Path, material: &tls::Material, pair: &tls::Pair) -> IdentityFiles {
    let files = IdentityFiles {
        certificate: dir.join("tls.crt"),
        key: dir.join("tls.key"),
        trust_bundle: dir.join("ca.crt"),
    };
    std::fs::copy(&pair.certificate, &files.certificate).unwrap();
    std::fs::copy(&pair.key, &files.key).unwrap();
    std::fs::copy(&material.ca, &files.trust_bundle).unwrap();
    files
}

fn replace(files: &IdentityFiles, pair: &tls::Pair) {
    std::fs::copy(&pair.certificate, &files.certificate).unwrap();
    std::fs::copy(&pair.key, &files.key).unwrap();
}

#[test]
fn spiffe_ids_follow_the_spiffe_rules_and_name_engine_nodes() {
    let id = SpiffeId::parse("spiffe://corfedo.test/engine/search/search-0").unwrap();
    assert_eq!(id.trust_domain, "corfedo.test");
    assert_eq!(id.engine_node(), Some((EngineRole::Search, "search-0")));
    assert_eq!(
        id.to_string(),
        "spiffe://corfedo.test/engine/search/search-0"
    );
    assert_eq!(
        SpiffeId::parse("spiffe://corfedo.test/engine/indexer/i_1.a")
            .unwrap()
            .engine_node(),
        Some((EngineRole::Indexer, "i_1.a"))
    );
    for other in [
        "spiffe://corfedo.test/profile/gateway",
        "spiffe://corfedo.test/engine/worker/x",
        "spiffe://corfedo.test/engine/search",
        "spiffe://corfedo.test/engine/search/x/y",
    ] {
        assert_eq!(
            SpiffeId::parse(other).unwrap().engine_node(),
            None,
            "{other}"
        );
    }
    for invalid in [
        "https://corfedo.test/engine/search/x",
        "spiffe://Corfedo.test/engine/search/x",
        "spiffe:///engine/search/x",
        "spiffe://corfedo.test/engine//x",
        "spiffe://corfedo.test/engine/search/x/",
        "spiffe://corfedo.test/engine/search/..",
        "spiffe://corfedo.test/engine/search/a:b",
        "spiffe://corfedo.test/engine/search/x?y",
    ] {
        assert!(SpiffeId::parse(invalid).is_err(), "{invalid}");
    }
    assert!(segment_valid("search-0") && !segment_valid(".") && !segment_valid("a:b"));
}

#[test]
fn certificates_must_meet_the_svid_leaf_rules() {
    let root = tempfile::tempdir().unwrap();
    let material = tls::Material::generate(root.path());
    let id = tls::engine_id("search", "n");
    assert_eq!(
        leaf(&material.search.certificate).unwrap().id.to_string(),
        tls::engine_id("search", tls::NODE_ID)
    );
    let name = format!("URI:{id}");
    let cases = [
        (
            "ca",
            format!(
                "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,digitalSignature\nsubjectAltName={name}\n"
            ),
        ),
        (
            "cert-sign",
            format!("keyUsage=critical,digitalSignature,keyCertSign\nsubjectAltName={name}\n"),
        ),
        (
            "crl-sign",
            format!("keyUsage=critical,digitalSignature,cRLSign\nsubjectAltName={name}\n"),
        ),
        (
            "no-signature",
            format!("keyUsage=critical,keyEncipherment\nsubjectAltName={name}\n"),
        ),
        ("no-usage", format!("subjectAltName={name}\n")),
        (
            "server-only",
            format!(
                "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName={name}\n"
            ),
        ),
        (
            "client-only",
            format!(
                "keyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\nsubjectAltName={name}\n"
            ),
        ),
        (
            "two-uris",
            format!("keyUsage=critical,digitalSignature\nsubjectAltName={name},URI:{id}x\n"),
        ),
        (
            "no-uri",
            "keyUsage=critical,digitalSignature\nsubjectAltName=DNS:localhost\n".to_owned(),
        ),
        (
            "not-spiffe",
            "keyUsage=critical,digitalSignature\nsubjectAltName=URI:https://corfedo.test/x\n"
                .to_owned(),
        ),
    ];
    for (case, extensions) in cases {
        let pair = material.issue_with(&format!("leaf-{case}"), &extensions);
        assert!(
            leaf(&pair.certificate).is_err(),
            "{case} is not an X.509-SVID leaf"
        );
    }
    let without_extended = material.issue_with(
        "plain",
        &format!("keyUsage=critical,digitalSignature\nsubjectAltName={name}\n"),
    );
    leaf(&without_extended.certificate).unwrap();
}

#[test]
fn reload_replaces_identity_and_trust_independently_and_retires_channels() {
    let root = tempfile::tempdir().unwrap();
    let material = tls::Material::generate(&root.path().join("material"));
    let files = files(root.path(), &material, &material.search);
    let credentials = Credentials::load(files.clone(), EngineRole::Search).unwrap();
    let changes = credentials.channel_changes();
    assert_eq!(credentials.node_id(), tls::NODE_ID);
    assert_eq!(credentials.reload(), None, "unchanged files");
    assert!(!changes.has_changed().unwrap());

    // A renewed certificate of the same node replaces the identity and retires channels.
    let renewed = material.issue("renewed", &tls::engine_id("search", tls::NODE_ID));
    replace(&files, &renewed);
    assert_eq!(credentials.reload(), None);
    assert_eq!(credentials.current().channel_generation, 1);
    assert_eq!(
        credentials.current().identity.key.cert[0].as_ref(),
        CertificateDer::pem_file_iter(&renewed.certificate)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .as_ref()
    );
    assert!(changes.has_changed().unwrap());

    // A certificate of another node, another role, or with a mismatched key keeps the last identity and fails readiness.
    for (pair, case) in [
        (
            material.issue("other", &tls::engine_id("search", "other")),
            "another node",
        ),
        (material.indexer.clone(), "another role"),
        (
            tls::Pair {
                certificate: material.control.certificate.clone(),
                key: renewed.key.clone(),
            },
            "a mismatched key",
        ),
    ] {
        replace(&files, &pair);
        assert!(credentials.reload().is_some(), "{case}");
        assert_eq!(credentials.current().channel_generation, 1, "{case}");
        assert_eq!(credentials.node_id(), tls::NODE_ID);
    }
    replace(&files, &renewed);
    assert_eq!(credentials.reload(), None, "the previous files again");

    // Adding a CA changes the trust without retiring channels; removing one retires them.
    let other = tls::Material::generate(&root.path().join("other"));
    let both = [
        std::fs::read(&material.ca).unwrap(),
        std::fs::read(&other.ca).unwrap(),
    ]
    .concat();
    std::fs::write(&files.trust_bundle, &both).unwrap();
    assert_eq!(credentials.reload(), None);
    let current = credentials.current();
    assert_eq!(
        (current.trust_generation, current.channel_generation),
        (1, 1)
    );

    // The bundle without the node's own CA takes effect; the node is unready until its certificate chains again.
    std::fs::copy(&other.ca, &files.trust_bundle).unwrap();
    let problem = credentials.reload().expect("the identity no longer chains");
    assert!(problem.contains("does not chain"), "{problem}");
    let current = credentials.current();
    assert_eq!(
        (current.trust_generation, current.channel_generation),
        (2, 2)
    );
    let moved = files.clone();
    replace(
        &moved,
        &other.issue("moved", &tls::engine_id("search", tls::NODE_ID)),
    );
    assert_eq!(credentials.reload(), None, "a certificate under the new CA");

    // An unreadable bundle keeps the last one.
    std::fs::write(&files.trust_bundle, "not a bundle").unwrap();
    assert!(credentials.reload().unwrap().contains("trust bundle"));
    assert_eq!(credentials.current().trust_generation, 2);
}

fn expired_and_unchained(root: &Path, material: &tls::Material) -> Vec<(tls::Pair, &'static str)> {
    let id = tls::engine_id("search", tls::NODE_ID);
    let other = tls::Material::generate(&root.join("other-ca"));
    vec![
        (
            material.issue_valid(
                "expired",
                &id,
                &[
                    "-not_before",
                    "20250101000000Z",
                    "-not_after",
                    "20250102000000Z",
                ],
            ),
            "expired",
        ),
        (
            material.issue_valid(
                "future",
                &id,
                &[
                    "-not_before",
                    "20990101000000Z",
                    "-not_after",
                    "20990102000000Z",
                ],
            ),
            "not yet valid",
        ),
        (other.search.clone(), "issued by another CA"),
    ]
}

#[test]
fn identities_that_only_fail_the_chain_load_unready_until_replaced() {
    let root = tempfile::tempdir().unwrap();
    let material = tls::Material::generate(&root.path().join("material"));
    for (pair, case) in expired_and_unchained(root.path(), &material) {
        let dir = root.path().join(case.replace(' ', "-"));
        std::fs::create_dir_all(&dir).unwrap();
        let files = files(&dir, &material, &pair);
        let credentials = Credentials::load(files.clone(), EngineRole::Search)
            .unwrap_or_else(|e| panic!("{case}: {e:#}"));
        let problem = credentials
            .reload()
            .unwrap_or_else(|| panic!("an identity {case} is ready"));
        assert!(
            problem.contains("does not chain to the trust bundle"),
            "{case}: {problem}"
        );
        replace(&files, &material.search);
        assert_eq!(credentials.reload(), None, "{case}, replaced");
    }
}

#[tokio::test(start_paused = true)]
async fn the_monitor_names_an_expired_identity_at_start_and_clears_it_after_a_replacement() {
    use corfedo_runtime::{
        certificates::{Checker, Watched},
        identity::RELOAD_INTERVAL,
        readiness::Readiness,
    };
    let root = tempfile::tempdir().unwrap();
    let material = tls::Material::generate(&root.path().join("material"));
    let (expired, _) = expired_and_unchained(root.path(), &material).remove(0);
    let files = files(root.path(), &material, &expired);
    let credentials = Credentials::load(files.clone(), EngineRole::Search).unwrap();
    let readiness = std::sync::Arc::new(Readiness::open(root.path()));
    let checker = Checker::new(
        "search",
        vec![
            Watched {
                usage: "served",
                path: files.certificate.clone(),
            },
            Watched {
                usage: "trusted",
                path: files.trust_bundle.clone(),
            },
        ],
    );
    let stop = tokio_util::sync::CancellationToken::new();
    let monitor = credentials.monitor(checker, readiness.clone(), stop.clone());
    let mut report = readiness.report();
    for _ in 0..100 {
        if report.identity.is_some() && !report.certificates.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        report = readiness.report();
    }
    assert!(!report.ready);
    assert!(report.identity.unwrap().contains("expired"));
    let named: Vec<_> = report
        .certificates
        .iter()
        .map(|c| (c.path.clone(), c.problem.as_str()))
        .collect();
    assert_eq!(
        named,
        [(files.certificate.display().to_string(), "expired")]
    );

    replace(&files, &material.search);
    tokio::time::sleep(RELOAD_INTERVAL + std::time::Duration::from_secs(1)).await;
    let report = readiness.report();
    assert_eq!(report.identity, None, "the replaced identity chains");
    assert!(report.certificates.is_empty(), "{:?}", report.certificates);
    stop.cancel();
    monitor.await.unwrap();
}
