//! Golden payloads per ecosystem. `CORFEDO_UPDATE_GOLDEN=1` rewrites the expected files after a reviewed change.
mod support;
use corfedo_deps::DepRegistry;
use std::path::Path;

#[test]
fn every_ecosystem_fixture_matches_its_golden_payload() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let mut cases: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    cases.sort();
    assert_eq!(cases.len(), 32);
    let registry = DepRegistry::new();
    let mut ecosystems = std::collections::BTreeSet::new();
    for case in cases {
        let payload = support::extract_dir(&registry, &case);
        payload.validate().unwrap();
        ecosystems.extend(payload.files.iter().map(|f| format!("{:?}", f.ecosystem)));
        let actual = serde_json::to_string_pretty(&payload).unwrap() + "\n";
        let expected_path = case.with_extension("json");
        if std::env::var_os("CORFEDO_UPDATE_GOLDEN").is_some() {
            std::fs::write(&expected_path, &actual).unwrap();
        }
        let expected = std::fs::read_to_string(&expected_path).unwrap();
        assert_eq!(actual, expected, "{}", case.display());
        let decoded: corfedo_deps::Dependencies = serde_json::from_str(&expected).unwrap();
        assert_eq!(decoded, payload);
    }
    assert_eq!(ecosystems.len(), 19, "{ecosystems:?}");
}

#[test]
fn poetry_fixture_has_a_rooted_requests_to_certifi_path() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/pypi");
    let payload = support::extract_dir(&DepRegistry::new(), &root);
    payload.validate().unwrap();

    let lockfile = payload
        .files
        .iter()
        .position(|file| file.path == "poetry.lock")
        .unwrap() as u32;
    let requests = payload
        .packages
        .iter()
        .position(|package| {
            package.file == lockfile && package.name == "requests" && package.version == "2.31.0"
        })
        .unwrap() as u32;
    let certifi = payload
        .packages
        .iter()
        .position(|package| {
            package.file == lockfile && package.name == "certifi" && package.version == "2023.11.17"
        })
        .unwrap() as u32;
    let requirement = payload
        .requirements
        .iter()
        .find(|requirement| {
            requirement.file == lockfile
                && requirement.from == Some(requests)
                && requirement.name == "certifi"
                && requirement.constraint == ">=2017.4.17"
        })
        .unwrap();
    let requests_is_root = payload.packages[requests as usize].is_direct == Some(true)
        || payload.requirements.iter().any(|requirement| {
            requirement.file == lockfile
                && requirement.from.is_none()
                && requirement.resolved_to == Some(requests)
        });

    assert_eq!(
        (requests_is_root, requirement.resolved_to),
        (true, Some(certifi)),
        "the manifest's requests dependency must be a lockfile root with a resolved edge to certifi"
    );
}
