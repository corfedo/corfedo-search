mod support;
use corfedo_indexer::*;
use support::*;
#[test]
fn exclusion_overrides_apply_to_shards_modules_and_dependencies() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "vendor/lib/src/core.rs", "fn shared() {}\n");
    write(
        src.path(),
        "vendor/lib/Cargo.toml",
        "[package]\nname='included'\nversion='1'\n[dependencies]\nserde='1'\n",
    );
    write(src.path(), "vendor/other/a.rs", "fn excluded() {}\n");
    let mut o = options(dest.path());
    o.exclusions.includes.push("vendor/lib/**".into());
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert!(paths(&out).contains(&"vendor/lib/src/core.rs".into()));
    assert!(!paths(&out).iter().any(|p| p.contains("other")));
    assert_eq!(modules(&out)[0].identity.path, "vendor/lib/src");
    assert_eq!(deps(&out).requirements.len(), 1);
    assert!(deps(&out).published.iter().any(|p| p.name == "included"));
}

#[test]
fn deliberate_manifest_inclusion_preserves_declared_and_installed_facts() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "package.json",
        r#"{"name":"app","dependencies":{"lodash":"^4"}}"#,
    );
    write(
        src.path(),
        "package-lock.json",
        r#"{"lockfileVersion":3,"packages":{"":{"dependencies":{"lodash":"^4"}},"node_modules/lodash":{"version":"4.17.21"}}}"#,
    );
    let mut o = options(dest.path());
    o.exclusions.excludes.push("*.json".into());
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert!(paths(&out).is_empty());
    let d = deps(&out);
    assert!(
        d.requirements
            .iter()
            .any(|r| r.file == 1 && r.from.is_none())
    );
    assert_eq!(d.packages.len(), 1);
    assert_eq!(d.packages[0].file, 0);
}

#[test]
fn explicit_manifest_exclusion_can_disable_policy_bypass() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "package.json", "invalid");
    let mut o = options(dest.path());
    o.exclusions.excludes.push("*.json".into());
    o.exclusions.include_dependency_files = false;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    // The excluded manifest is a file without evidence, not a parse failure.
    let d = deps(&out);
    assert_eq!(d.files.len(), 1);
    assert_eq!(d.files[0].outcome, corfedo_deps::FileOutcome::Excluded);
    assert!(d.requirements.is_empty());
    assert_eq!(diagnostic_count(&out, "excluded-file"), 1);
}

#[test]
fn skips_binary_oversized_and_generated_inputs_with_diagnostics() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "a.rs", "fn a() {}\n");
    std::fs::write(src.path().join("binary.rs"), [0, 255]).unwrap();
    write(src.path(), "big.rs", &"x".repeat(8 * 1024 * 1024 + 1));
    write(src.path(), "app.min.js", "minified");
    write(src.path(), "terraform.tfstate", "{}");
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(paths(&out), ["a.rs", "app.min.js"]);
    assert_eq!(stored(&out), ["app.min.js"]);
    for code in ["binary-policy", "file-size-policy", "excluded-file"] {
        assert_eq!(diagnostic_count(&out, code), 1, "{code}");
    }
}

#[cfg(unix)]
#[test]
fn symlink_policy_confines_inventory_and_read() {
    let src = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.rs", "fn secret() {}\n");
    std::os::unix::fs::symlink(outside.path(), src.path().join("outside")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.rs"),
        src.path().join("secret.rs"),
    )
    .unwrap();
    let i = Inventory::scan(
        src.path(),
        &policy(),
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    assert!(i.file_count == 0);
    assert_eq!(i.diagnostics().unwrap().count(), 2);
    let file = InventoryFile {
        path: corfedo_model::RepositoryPath::new("secret.rs".into()).unwrap(),
        size: 15,
        text: true,
        stored: false,
        include_override: false,
        dependencies: DependencyInput::None,
    };
    assert!(i.read(&file).is_err());
}

#[test]
fn names_with_colons_and_backslashes_are_indexed() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "snapshots/Error: limit out of range.snap",
        "limit\n",
    );
    write(src.path(), "a\\b.rs", "fn a() {}\n");
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        paths(&out),
        ["a\\b.rs", "snapshots/Error: limit out of range.snap"]
    );
}

#[test]
fn unrepresentable_names_and_deep_directories_are_left_out_with_diagnostics() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(src.path(), "a.rs", "fn a() {}\n");
    write(src.path(), "Icon\r", "icon");
    write(src.path(), "ctl\u{1}/inner.rs", "fn inner() {}\n");
    let deep = vec!["d"; 129].join("/");
    write(src.path(), &format!("{deep}/deep.rs"), "fn deep() {}\n");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        std::fs::write(
            src.path().join(std::ffi::OsStr::from_bytes(b"bad\xff.rs")),
            "fn bad() {}\n",
        )
        .unwrap();
    }
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(paths(&out), ["a.rs"]);
    let unrepresentable_count = if cfg!(target_os = "linux") { 3 } else { 2 };
    assert_eq!(
        diagnostic_count(&out, UNREPRESENTABLE_PATH),
        unrepresentable_count
    );
    assert_eq!(diagnostic_count(&out, "directory-depth-policy"), 1);
    // The inventory records each left-out entry; the manifest counts them.
    let inventory = Inventory::scan(
        src.path(),
        &options(dest.path()).exclusions,
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    let diagnostics = inventory
        .diagnostics()
        .unwrap()
        .collect::<anyhow::Result<Vec<_>>>()
        .unwrap();
    let mut unrepresentable: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == UNREPRESENTABLE_PATH)
        .map(|d| {
            assert!(d.path.is_none());
            d.message.split(" is left out").next().unwrap().to_owned()
        })
        .collect();
    unrepresentable.sort();
    let mut expected = vec![r#""Icon\r""#, r#""ctl\u{1}""#];
    if cfg!(target_os = "linux") {
        expected.push(r#""bad\xFF.rs""#);
    }
    expected.sort();
    assert_eq!(unrepresentable, expected);
    let depth: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == "directory-depth-policy")
        .map(|d| d.path.as_ref().unwrap().as_str().to_owned())
        .collect();
    assert_eq!(depth, [deep]);
}

#[test]
fn malformed_patterns_and_invalid_budgets_fail() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let mut o = options(dest.path());
    o.exclusions.excludes.push("[".into());
    assert!(build(src.path(), &o, &Cancellation::default(), |_| {}).is_err());
    o = options(dest.path());
    o.partition_bytes = 0;
    assert!(build(src.path(), &o, &Cancellation::default(), |_| {}).is_err());
}

#[test]
fn unreadable_or_changed_inventory_file_fails() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "a.rs", "fn a() {}\n");
    let i = Inventory::scan(
        src.path(),
        &policy(),
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    std::fs::remove_file(src.path().join("a.rs")).unwrap();
    assert!(
        i.read(&i.files().unwrap().next().unwrap().unwrap())
            .is_err()
    );
}

#[test]
fn text_reads_stop_at_a_binary_prefix_and_keep_whole_file_semantics() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let mut late_nul = "a".repeat(9000).into_bytes();
    late_nul.push(0);
    let mut split = "a".repeat(8191).into_bytes();
    split.extend("é\n".as_bytes());
    let files: [(&str, Vec<u8>); 6] = [
        (
            "png.rs",
            [b"\x89PNG\r\n\x1a\n\0".as_slice(), &[1; 20000]].concat(),
        ),
        ("late_nul.rs", late_nul),
        ("latin1.rs", [b"// ".as_slice(), &[0xe9; 4]].concat()),
        ("truncated.rs", "fn é".as_bytes()[..4].to_vec()),
        ("split.rs", split),
        ("empty.rs", Vec::new()),
    ];
    for (path, bytes) in &files {
        std::fs::write(src.path().join(path), bytes).unwrap();
    }
    let i = Inventory::scan(
        src.path(),
        &policy(),
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    let read: std::collections::BTreeMap<_, _> = i
        .files()
        .unwrap()
        .map(|f| {
            let f = f.unwrap();
            (f.path.as_str().to_owned(), i.read_text(&f).unwrap())
        })
        .collect();
    assert_eq!(
        read["png.rs"],
        (
            b"\x89PNG\r\n\x1a\n\0"
                .iter()
                .copied()
                .chain([1; 8183])
                .collect(),
            false
        )
    );
    assert!(!read["latin1.rs"].1);
    assert!(!read["truncated.rs"].1);
    // A prefix that looks like text is read whole; the build's whole-file check rejects the late NUL.
    assert_eq!(read["late_nul.rs"], (files[1].1.clone(), true));
    assert_eq!(read["split.rs"], (files[4].1.clone(), true));
    assert_eq!(read["empty.rs"], (Vec::new(), true));
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(paths(&out), ["empty.rs", "split.rs"]);
    // late_nul.rs, latin1.rs, png.rs and truncated.rs.
    assert_eq!(diagnostic_count(&out, "binary-policy"), 4);
}

#[test]
fn artifact_output_cannot_be_part_of_source_inventory() {
    let src = tempfile::tempdir().unwrap();
    let output = src.path().join("artifacts");
    let error = build(
        src.path(),
        &options(&output),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("outside the source root"));
}

#[test]
fn wide_inventory_exceeds_old_repository_limits_and_merges_deterministically() {
    let src = tempfile::tempdir().unwrap();
    // One wide directory also exercises traversal without retaining its entries.
    const COUNT: u64 = 100_050;
    for i in (0..COUNT).rev() {
        std::fs::File::create(src.path().join(format!("file-{i:06}.rs"))).unwrap();
    }
    write(src.path(), "vendor/skipped.rs", "excluded");
    let policy = policy();
    let deps = corfedo_deps::DepRegistry::new();
    for _ in 0..2 {
        let inventory =
            Inventory::scan(src.path(), &policy, &deps, &Cancellation::default()).unwrap();
        assert_eq!(inventory.file_count, COUNT);
        assert_eq!(inventory.visited_entries, COUNT + 1);
        assert!(inventory.merge_passes() >= 2);
        let mut count = 0;
        for (i, file) in inventory.files().unwrap().enumerate() {
            let file = file.unwrap();
            assert_eq!(file.path.as_str(), format!("file-{i:06}.rs"));
            assert_eq!(file.size, 0);
            count += 1;
        }
        assert_eq!(count, COUNT);
        let excluded = inventory
            .diagnostics()
            .unwrap()
            .collect::<anyhow::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(excluded.len(), 1);
        assert_eq!(excluded[0].path.as_ref().unwrap().as_str(), "vendor");
        assert_eq!(excluded[0].code, "excluded-directory");
    }
}

#[test]
fn sorted_inventory_preserves_nested_paths_and_include_overrides() {
    let src = tempfile::tempdir().unwrap();
    for path in [
        "z.rs",
        "a/b.rs",
        "a.rs",
        "vendor/wanted/lib.rs",
        "vendor/other/lib.rs",
    ] {
        write(src.path(), path, "source");
    }
    let mut policy = support::policy();
    policy.includes.push("vendor/wanted/**".into());
    let inventory = Inventory::scan(
        src.path(),
        &policy,
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    let paths = inventory
        .files()
        .unwrap()
        .map(|f| f.unwrap().path.as_str().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(paths, ["a.rs", "a/b.rs", "vendor/wanted/lib.rs", "z.rs"]);
    assert_eq!(inventory.diagnostics().unwrap().count(), 1);
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(
        Inventory::scan(
            src.path(),
            &policy,
            &corfedo_deps::DepRegistry::new(),
            &cancelled
        )
        .is_err()
    );
}

#[test]
fn narrow_include_does_not_visit_unrelated_excluded_tree() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "vendor/wanted/lib.rs", "source");
    for i in 0..100 {
        write(src.path(), &format!("vendor/other/{i}.rs"), "excluded");
    }
    let mut policy = support::policy();
    policy.includes.push("vendor/wanted/*.rs".into());
    let inventory = Inventory::scan(
        src.path(),
        &policy,
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    assert_eq!(inventory.visited_entries, 4);
    assert_eq!(inventory.file_count, 1);
    let diagnostic = inventory.diagnostics().unwrap().next().unwrap().unwrap();
    assert_eq!(diagnostic.code, "excluded-directory");
    assert_eq!(diagnostic.path.unwrap().as_str(), "vendor/other");
    // A wildcard prefix must conservatively traverse to discover the override.
    policy.includes = vec!["**/other/9?.rs".into()];
    let inventory = Inventory::scan(
        src.path(),
        &policy,
        &corfedo_deps::DepRegistry::new(),
        &Cancellation::default(),
    )
    .unwrap();
    assert_eq!(inventory.file_count, 10);
}
