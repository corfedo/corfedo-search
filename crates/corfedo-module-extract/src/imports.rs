use std::collections::HashSet;
const NOISE_SEGMENTS: &[&str] = &[
    "com", "org", "github", "src", "lib", "internal", "pkg", "main", "test", "tests", "spec",
    "www", "net", "io", "dev", "go", "mod",
];

/// The distinct lowercase segments of parsed imports, split at path separators and spaces.
/// Segments shorter than three bytes and host or layout names (`com`, `src`, ...) are dropped.
pub fn import_terms(imports: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<String> = Vec::new();
    for import in imports {
        for segment in import.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')) {
            let lower = segment.to_lowercase();
            if lower.len() < 3 || lower.len() > crate::limits::IMPORT_BYTES {
                continue;
            }
            if NOISE_SEGMENTS.contains(&lower.as_str()) {
                continue;
            }
            if seen.insert(lower.clone()) {
                result.push(lower);
                if result.len() == crate::limits::IMPORT_TERMS {
                    return result;
                }
            }
        }
    }
    result
}

#[cfg(test)]
#[path = "../tests/unit/imports.rs"]
mod unit_tests;
