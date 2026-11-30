use corfedo_scoring::*;
#[test]
fn relevance_precedes_canonical_identity() {
    let a = StableRank {
        relevance: 100,
        identity: (2, 10, 0),
    };
    let b = StableRank {
        relevance: 99,
        identity: (1, 0, 0),
    };
    assert!(a < b);
    assert!(
        StableRank {
            relevance: 100,
            identity: (1, 0, 0)
        } < StableRank {
            relevance: 100,
            identity: (1, 0, 1)
        }
    );
}

#[test]
fn finite_scores_and_top_level_categories() {
    assert_eq!(quantize(f32::NAN), 0);
    assert_eq!(quantize(f32::INFINITY), 0);
    assert_eq!(quantize(-1.0), 0);
    assert_eq!(saturate(0, 0.0), 0.0);
    assert!(file_traits("tests/a.rs").test);
    assert!(file_traits("dist/a.js").generated);
    assert!(file_traits("a.PNG").binary);
}

#[test]
fn best_chunk_uses_structural_score_and_sanitizes_nonfinite_signals() {
    let scorer = StructuralScorer::new(ScoringConfig::default());
    let mut a = ChunkScore {
        score: 2000.0,
        start_byte: 0,
        end_byte: 1,
        is_definition: false,
        has_word_boundary: false,
        has_partial_boundary: false,
        has_case_exact: false,
        symbol_kind_multiplier: 0.0,
    };
    let mut b = a.clone();
    b.score = 1000.0;
    b.is_definition = true;
    let priors = FilePriors {
        traits: FileTraits::default(),
        filename_base_matches: false,
        occurrence_count: 1,
    };
    assert_eq!(
        scorer
            .score_file(&[a.clone(), b.clone()], &priors)
            .best_chunk_idx,
        1
    );
    assert_eq!(
        scorer.score_file(&[b.clone(), b], &priors).best_chunk_idx,
        0
    );
    a.score = f32::NAN;
    a.symbol_kind_multiplier = f32::INFINITY;
    assert!(scorer.score_file(&[a], &priors).score.is_finite());
}

#[test]
fn canonical_symbol_kinds_have_explicit_importance() {
    use corfedo_query::SymbolKind::*;
    for (kind, want) in [
        (Class, 3.0),
        (Interface, 2.5),
        (Struct, 2.5),
        (Trait, 2.5),
        (Type, 2.5),
        (Function, 2.0),
        (Method, 2.0),
        (Constructor, 2.0),
        (Enum, 2.0),
        (Constant, 1.5),
        (Module, 1.5),
        (Macro, 1.5),
        (Variable, 1.0),
        (Property, 1.0),
        (Resource, 1.0),
    ] {
        assert_eq!(symbol_kind_factor(kind), want);
    }
}
