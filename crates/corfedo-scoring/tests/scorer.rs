use corfedo_scoring::*;

#[test]
fn default_config_matches_requirements() {
    let cfg = ScoringConfig::default();
    assert_eq!(cfg.definition_bonus, 7000);
    assert_eq!(cfg.filename_base_bonus, 7000);
    assert_eq!(cfg.word_boundary_bonus, 500);
    assert_eq!(cfg.partial_boundary_bonus, 50);
    assert_eq!(cfg.saturation_k, 1.2);
    assert_eq!(cfg.case_exact_bonus, 300);
}

#[test]
fn empty_chunks_returns_zero() {
    let scorer = StructuralScorer::new(ScoringConfig::default());
    let priors = FilePriors {
        traits: FileTraits::default(),
        filename_base_matches: false,
        occurrence_count: 0,
    };
    let result = scorer.score_file(&[], &priors);
    assert_eq!(result.score, 0.0);
}

#[test]
fn test_file_gets_penalized() {
    let scorer = StructuralScorer::new(ScoringConfig::default());
    let chunks = vec![ChunkScore {
        score: 1000.0,
        start_byte: 0,
        end_byte: 100,
        is_definition: false,
        has_word_boundary: false,
        has_partial_boundary: false,
        has_case_exact: false,
        symbol_kind_multiplier: 0.0,
    }];
    let normal = scorer.score_file(
        &chunks,
        &FilePriors {
            traits: FileTraits::default(),
            filename_base_matches: false,
            occurrence_count: 0,
        },
    );
    let test = scorer.score_file(
        &chunks,
        &FilePriors {
            traits: file_traits("tests/a.rs"),
            filename_base_matches: false,
            occurrence_count: 0,
        },
    );
    assert!(normal.score > test.score);
}

#[test]
fn case_exact_bonus_increases_score() {
    let scorer = StructuralScorer::new(ScoringConfig::default());
    let priors = FilePriors {
        traits: FileTraits::default(),
        filename_base_matches: false,
        occurrence_count: 1,
    };

    let without_case_exact = vec![ChunkScore {
        score: 1000.0,
        start_byte: 0,
        end_byte: 100,
        is_definition: false,
        has_word_boundary: false,
        has_partial_boundary: false,
        has_case_exact: false,
        symbol_kind_multiplier: 0.0,
    }];

    let with_case_exact = vec![ChunkScore {
        score: 1000.0,
        start_byte: 0,
        end_byte: 100,
        is_definition: false,
        has_word_boundary: false,
        has_partial_boundary: false,
        has_case_exact: true,
        symbol_kind_multiplier: 0.0,
    }];

    let score_without = scorer.score_file(&without_case_exact, &priors);
    let score_with = scorer.score_file(&with_case_exact, &priors);

    assert!(
        score_with.score > score_without.score,
        "case_exact chunk ({}) should score higher than non-case_exact ({})",
        score_with.score,
        score_without.score
    );
    let expected_diff = ScoringConfig::default().case_exact_bonus as f32;
    let actual_diff = score_with.score - score_without.score;
    assert!(
        (actual_diff - expected_diff).abs() < 0.01,
        "expected diff {}, got {}",
        expected_diff,
        actual_diff
    );
}
