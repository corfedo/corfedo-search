use corfedo_module_extract::module_category;

#[test]
fn module_categories_follow_the_shared_path_traits() {
    for (path, category) in [
        ("tests/Corfedo.Features.Tests/Search", "tests"),
        ("crates/corfedo-search/tests", "tests"),
        ("spec/models", "tests"),
        ("src/__tests__", "tests"),
        ("src/Corfedo.Data/Migrations", "generated"),
        ("obj/generated/MessagePack", "generated"),
        ("vendor/github.com/pkg", "vendor"),
        ("crates/corfedo-host/examples", "examples"),
        ("docs/samples", "examples"),
        ("src/Corfedo.Features/Search", "source"),
        (".", "source"),
    ] {
        assert_eq!(module_category(path), category, "{path}");
    }
}
