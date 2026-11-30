use crate::saturation::saturate;
use crate::signals::{ChunkScore, FilePriors, FileScore, ScoreBreakdown};

pub struct ScoringConfig {
    pub definition_bonus: u32,
    pub filename_base_bonus: u32,
    pub word_boundary_bonus: u32,
    pub partial_boundary_bonus: u32,
    pub case_exact_bonus: u32,
    pub symbol_kind_base: u32,
    pub saturation_k: f32,
}

impl Default for ScoringConfig {
    fn default() -> Self {
        Self {
            definition_bonus: 7000,
            filename_base_bonus: 7000,
            word_boundary_bonus: 500,
            partial_boundary_bonus: 50,
            case_exact_bonus: 300,
            symbol_kind_base: 100,
            saturation_k: 1.2,
        }
    }
}

pub struct StructuralScorer {
    config: ScoringConfig,
}

impl StructuralScorer {
    pub fn new(config: ScoringConfig) -> Self {
        Self { config }
    }

    pub fn score_file(&self, chunks: &[ChunkScore], priors: &FilePriors) -> FileScore {
        if chunks.is_empty() {
            return FileScore {
                score: 0.0,
                best_chunk_idx: 0,
                debug_breakdown: ScoreBreakdown {
                    chunk_component: 0.0,
                    saturation_component: 0.0,
                    structural_component: 0.0,
                    trait_factor: 1.0,
                },
            };
        }

        let (best_idx, chunk_score) = chunks
            .iter()
            .enumerate()
            .map(|(i, chunk)| (i, self.score_chunk(chunk)))
            .max_by(|(i, a), (j, b)| a.total_cmp(b).then_with(|| j.cmp(i)))
            .expect("nonempty chunks");

        let saturation_component = saturate(priors.occurrence_count, self.config.saturation_k)
            * self.config.word_boundary_bonus as f32;

        let structural_component = if priors.filename_base_matches {
            self.config.filename_base_bonus as f32
        } else {
            0.0
        };

        let trait_factor = priors.traits.factor(
            crate::TraitPreference::default(),
            priors.filename_base_matches,
        );

        let raw = chunk_score + saturation_component + structural_component;
        let score = raw * trait_factor;

        FileScore {
            score,
            best_chunk_idx: best_idx,
            debug_breakdown: ScoreBreakdown {
                chunk_component: chunk_score,
                saturation_component,
                structural_component,
                trait_factor,
            },
        }
    }

    fn score_chunk(&self, chunk: &ChunkScore) -> f32 {
        let base = if chunk.score.is_finite() {
            chunk.score.max(0.0)
        } else {
            0.0
        };
        let kind = if chunk.symbol_kind_multiplier.is_finite() {
            chunk.symbol_kind_multiplier.clamp(0.0, 10.0)
        } else {
            0.0
        };
        base + if chunk.is_definition {
            self.config.definition_bonus as f32
        } else {
            0.0
        } + if chunk.has_word_boundary {
            self.config.word_boundary_bonus as f32
        } else {
            0.0
        } + if chunk.has_partial_boundary {
            self.config.partial_boundary_bonus as f32
        } else {
            0.0
        } + if chunk.has_case_exact {
            self.config.case_exact_bonus as f32
        } else {
            0.0
        } + self.config.symbol_kind_base as f32 * kind
    }
}
