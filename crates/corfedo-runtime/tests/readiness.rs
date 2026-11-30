use corfedo_runtime::readiness::{Readiness, read};

#[test]
fn loaded_is_published_and_outlives_a_lost_registration() {
    let dir = tempfile::tempdir().unwrap();
    let readiness = Readiness::open(dir.path());
    let report = read(dir.path()).unwrap();
    assert!(!report.loaded && !report.passes(false) && !report.passes(true));

    readiness.set_registered(true);
    let report = read(dir.path()).unwrap();
    assert!(report.passes(false), "registered");
    assert!(!report.passes(true), "registered before its loads ended");

    readiness.set_loaded();
    assert!(readiness.loaded());
    let report = read(dir.path()).unwrap();
    assert!(report.loaded && report.passes(false) && report.passes(true));

    readiness.set_registered(false);
    let report = read(dir.path()).unwrap();
    assert!(report.loaded, "loaded stays");
    assert!(
        !report.passes(false) && !report.passes(true),
        "unregistered"
    );

    readiness.set_registered(true);
    assert!(read(dir.path()).unwrap().passes(true));
}

#[test]
fn a_new_process_starts_not_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let previous = Readiness::open(dir.path());
    previous.set_registered(true);
    previous.set_loaded();
    drop(previous);
    let readiness = Readiness::open(dir.path());
    assert!(!readiness.loaded());
    assert_eq!(read(dir.path()).unwrap(), Default::default());
}
