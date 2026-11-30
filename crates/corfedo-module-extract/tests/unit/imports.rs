use super::*;

fn terms(imports: &[&str]) -> Vec<String> {
    import_terms(&imports.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

#[test]
fn import_terms_split_paths_and_drop_noise() {
    assert_eq!(
        terms(&[
            "github.com/org/tokio/sync",
            "com.org.spring.boot.Application",
            "std::collections HashMap HashSet",
            "App\\Models\\User",
            "@angular/core",
        ]),
        [
            "tokio",
            "sync",
            "spring",
            "boot",
            "application",
            "std",
            "collections",
            "hashmap",
            "hashset",
            "app",
            "models",
            "user",
            "angular",
            "core"
        ]
    );
}

#[test]
fn import_terms_keep_hyphenated_packages_and_deduplicate() {
    assert_eq!(
        terms(&["merge-descriptors", "./router/index", "../router"]),
        ["merge-descriptors", "router", "index"]
    );
}

#[test]
fn import_terms_retain_every_distinct_term() {
    let imports: Vec<String> = (0..100)
        .map(|i| format!("very_long_package_name_{i}"))
        .collect();
    assert_eq!(import_terms(&imports).len(), 100);
}
