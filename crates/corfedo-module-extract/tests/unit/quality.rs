use super::*;

fn make_metadata(overrides: impl FnOnce(&mut RawModuleMetadata)) -> RawModuleMetadata {
    let mut m = RawModuleMetadata {
        module_path: "src/auth".to_string(),
        leaf_dir: "auth".to_string(),
        filenames: vec!["handler.rs".to_string(), "middleware.rs".to_string()],
        identifiers: vec![
            ("authenticate".to_string(), 5),
            ("authorize".to_string(), 3),
        ],
        imports: vec!["tokio".to_string(), "serde".to_string()],
        file_count: 4,
        source_file_count: 4,
        total_lines: 400,
        symbol_count: 20,
        has_entrypoint: false,
        depth: 2,
    };
    overrides(&mut m);
    m
}

#[test]
fn score_clamped_to_unit_interval() {
    // High-signal module should cap at 1.0
    let m = make_metadata(|m| {
        m.has_entrypoint = true;
        m.file_count = 10;
        m.source_file_count = 10;
        m.symbol_count = 100;
        m.imports = (0..20).map(|i| format!("pkg{i}")).collect();
    });
    let score = compute_quality_score(&m);
    assert!(score <= 1.0, "score was {score}");
    assert!(score >= 0.0, "score was {score}");
}

// Categories are not quality penalties.
#[test]
fn test_dirs_score_like_their_structure() {
    let tests = make_metadata(|m| {
        m.module_path = "src/tests".to_string();
        m.leaf_dir = "tests".to_string();
        m.filenames = vec!["handler.rs".to_string(), "middleware.rs".to_string()];
    });
    let source = make_metadata(|m| {
        m.module_path = "src/other".to_string();
        m.leaf_dir = "other".to_string();
    });
    assert_eq!(
        compute_quality_score(&tests),
        compute_quality_score(&source)
    );
}

#[test]
fn signal_keyword_boosts_score() {
    let no_signal = make_metadata(|m| {
        m.leaf_dir = "xyz".to_string();
        m.filenames = vec!["foo.rs".to_string()];
    });
    let with_signal = make_metadata(|_| {});
    assert!(
        compute_quality_score(&with_signal) > compute_quality_score(&no_signal),
        "signal keywords should boost score"
    );
}

#[test]
fn massive_dir_penalized() {
    let m = make_metadata(|m| {
        m.file_count = 500;
        m.source_file_count = 500;
        m.total_lines = 50000;
    });
    let score = compute_quality_score(&m);
    assert!(score < 0.5, "massive dir score was {score}");
}

#[test]
fn depth_penalty_applied() {
    let shallow = make_metadata(|m| m.depth = 3);
    let deep = make_metadata(|m| m.depth = 10);
    assert!(
        compute_quality_score(&shallow) > compute_quality_score(&deep),
        "deep dirs should score lower"
    );
}

#[test]
fn signal_keywords_has_sufficient_entries() {
    assert!(
        SIGNAL_KEYWORDS.len() >= 40,
        "expected >= 40 signal keywords, got {}",
        SIGNAL_KEYWORDS.len()
    );
}
