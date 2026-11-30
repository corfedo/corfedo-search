//! Quality scoring for modules.
//!
//! (file count, source ratio, signal keywords, entrypoints, imports, symbols,
//! healthy density) minus structural penalties (massive dirs, stubs, noise, depth).
//! Categories such as tests are not penalized here: the module category carries
//! them to query time. Final score clamped to [0.0, 1.0].

use crate::RawModuleMetadata;

/// Universal architecture concepts used for signal_leaf_dir and signal_filenames
/// architecturally significant code.
pub const SIGNAL_KEYWORDS: &[&str] = &[
    "auth",
    "cache",
    "handler",
    "router",
    "middleware",
    "service",
    "client",
    "provider",
    "scheduler",
    "migration",
    "parser",
    "crypto",
    "config",
    "database",
    "queue",
    "worker",
    "server",
    "api",
    "core",
    "util",
    "helper",
    "adapter",
    "factory",
    "registry",
    "resolver",
    "validator",
    "serializer",
    "encoder",
    "decoder",
    "storage",
    "transport",
    "protocol",
    "connector",
    "proxy",
    "monitor",
    "logger",
    "tracer",
    "filter",
    "interceptor",
    "pipeline",
    "executor",
    "dispatcher",
    "controller",
    "model",
    "repository",
    "store",
    "engine",
    "manager",
    "broker",
];

/// Leaf directory names that indicate noise (not architecturally significant).
const NOISE_LEAF_NAMES: &[&str] = &[
    "vendor",
    "dist",
    "node_modules",
    "target",
    "build",
    "out",
    "bin",
    "obj",
    ".git",
    "__pycache__",
    ".cache",
    "coverage",
    ".idea",
    ".vscode",
];

///
/// Returns a value in [0.0, 1.0]. Higher scores indicate more architecturally
/// significant directories (likely to be useful module ranking results).
pub fn compute_quality_score(metadata: &RawModuleMetadata) -> f32 {
    let mut score: f32 = 0.0;

    // --- Positive signals ---

    // ln(1 + file_count), capped at 4.0
    let file_count_signal = (1.0 + metadata.file_count as f64).ln() as f32;
    score += file_count_signal.min(4.0);

    // source_ratio: (source_files / total_files) * 4.0
    if metadata.file_count > 0 {
        let source_ratio = metadata.source_file_count as f32 / metadata.file_count as f32;
        score += source_ratio * 4.0;
    }

    // signal_leaf_dir: match leaf_dir against SIGNAL_KEYWORDS, * 4.0
    let leaf_lower = metadata.leaf_dir.to_lowercase();
    if SIGNAL_KEYWORDS.iter().any(|kw| leaf_lower.contains(kw)) {
        score += 4.0;
    }

    let filename_hits: u32 = metadata
        .filenames
        .iter()
        .filter(|f| {
            let fl = f.to_lowercase();
            SIGNAL_KEYWORDS.iter().any(|kw| fl.contains(kw))
        })
        .count()
        .min(5) as u32;
    score += filename_hits as f32 * 1.5;

    // entrypoint_present: * 3.0
    if metadata.has_entrypoint {
        score += 3.0;
    }

    // import_count: * 0.3, cap 20
    let import_count = metadata.imports.len().min(20) as f32;
    score += import_count * 0.3;

    let symbol_signal = (metadata.symbol_count as f32).sqrt().min(50.0);
    score += symbol_signal * 0.5;

    // healthy_density: 20-500 LOC/file mean, * 2.0
    if metadata.file_count > 0 && metadata.total_lines > 0 {
        let avg_loc = metadata.total_lines as f64 / metadata.file_count as f64;
        if (20.0..=500.0).contains(&avg_loc) {
            score += 2.0;
        }
    }

    // --- Penalties ---

    // massive_dir: 500+ files -> -8.0, 200+ files -> -3.0
    if metadata.file_count >= 500 {
        score -= 8.0;
    } else if metadata.file_count >= 200 {
        score -= 3.0;
    }

    // stub_files: < 5 LOC/file mean -> -2.0
    if metadata.file_count > 0 {
        let avg_loc = metadata.total_lines as f64 / metadata.file_count as f64;
        if avg_loc < 5.0 {
            score -= 2.0;
        }
    }

    // noise_leaf: * -5.0
    if NOISE_LEAF_NAMES.iter().any(|n| leaf_lower == *n) {
        score -= 5.0;
    }

    // depth_penalty: 0.5 per level beyond depth 6
    if metadata.depth > 6 {
        score -= (metadata.depth - 6) as f32 * 0.5;
    }

    // Normalize to [0, 1]. The theoretical max positive sum is ~55.5 (all
    // signals simultaneously at cap). Divide by this max so that an
    // "excellent" module scores ~0.5-0.8 and penalties can push poor
    // modules toward 0.
    const MAX_POSITIVE: f32 = 55.5;
    score /= MAX_POSITIVE;
    score.clamp(0.0, 1.0)
}

#[cfg(test)]
#[path = "../tests/unit/quality.rs"]
mod unit_tests;
