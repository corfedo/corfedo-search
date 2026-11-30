use super::*;

#[test]
fn file_build_error_reports_its_code_message_and_path() {
    let error = anyhow::Error::from(corfedo_indexer::BuildError(Diagnostic {
        code: "symbol-extraction-failed".into(),
        message: "grammar is incompatible with parser".into(),
        path: Some(RepositoryPath::new("src/lib.rs".into()).unwrap()),
    }))
    .context("partition 3");
    let failure = Failure::build(&error);
    assert_eq!(failure.kind, p::BuildFailureKind::Extraction);
    assert_eq!(
        failure.diagnostics,
        [p::Diagnostic {
            code: "symbol-extraction-failed".into(),
            message: "grammar is incompatible with parser".into(),
            path: Some("src/lib.rs".into()),
        }]
    );
}

#[test]
fn other_build_errors_report_their_bounded_error_chain() {
    let error =
        anyhow::anyhow!("{}", "é".repeat(MAX_DIAGNOSTIC_MESSAGE_BYTES)).context("spool write");
    let failure = Failure::build(&error);
    let [diagnostic] = &failure.diagnostics[..] else {
        panic!("one diagnostic")
    };
    assert_eq!(diagnostic.code, "build-error");
    assert!(diagnostic.message.starts_with("spool write: é"));
    assert!(diagnostic.message.len() <= MAX_DIAGNOSTIC_MESSAGE_BYTES);
    assert_eq!(diagnostic.path, None);
}

#[test]
fn every_failure_kind_names_its_cause() {
    for kind in [
        p::BuildFailureKind::Fetch,
        p::BuildFailureKind::Storage,
        p::BuildFailureKind::Cancelled,
        p::BuildFailureKind::ResourceLimit,
        p::BuildFailureKind::Internal,
    ] {
        let failure = Failure::from(kind);
        assert_eq!(failure.kind, kind);
        assert_eq!(failure.diagnostics.len(), 1);
        assert!(!failure.diagnostics[0].code.is_empty());
    }
}
