mod support;
use corfedo_indexer::*;
use corfedo_model::*;
use corfedo_shard::{ModuleCategory, ModuleField};
use support::*;
#[test]
fn rst_remains_searchable_without_source_or_symbol_diagnostics() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "docs/readme.rst",
        "Documentation\n=============\n",
    );
    write(src.path(), "src/readme.RST", "Notes\n=====\n");
    write(src.path(), "src/main.rs", "fn main() {}\n");
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(
        paths(&out),
        ["docs/readme.rst", "src/main.rs", "src/readme.RST"]
    );
    assert_eq!(diagnostic_count(&out, "unsupported-language"), 0);
    let modules = modules(&out);
    assert_eq!(modules, [("src".to_owned(), ModuleCategory::Source)]);
    // The module's surface holds its path and its source file names only.
    assert_eq!(
        module_postings(&out, ModuleField::Surface, "main"),
        [("src".to_owned(), 1)]
    );
    assert!(module_postings(&out, ModuleField::Surface, "rst").is_empty());
}

#[test]
fn file_over_the_encoded_size_bound_is_omitted_with_a_diagnostic() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    // 20 MiB of printable ASCII: about 18 M distinct quadgrams, so the bound of 22
    // bytes per posting exceeds the 256 MiB artifact limit.
    let mut seed = 7u64;
    let body: Vec<u8> = (0..20 << 20)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            32 + (seed % 95) as u8
        })
        .collect();
    std::fs::write(src.path().join("dense.txt"), body).unwrap();
    write(src.path(), "readme.txt", "kept");
    let mut options = options(dest.path());
    options.exclusions.max_file_bytes = 24 * 1024 * 1024;
    options.partition_bytes = 32 * 1024 * 1024;
    options.dependencies = false;
    let output = build(src.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(paths(&output), ["readme.txt"]);
    assert_eq!(diagnostic_count(&output, "file-omitted"), 1);
}

#[test]
fn file_over_the_partition_budget_builds_alone_with_its_symbols() {
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    write(source.path(), "a.txt", "before");
    write(source.path(), "z.txt", "after");
    let count = 400;
    let mut body = String::from("class Stubs {\n");
    for ordinal in 0..count {
        body.push_str(&format!("    public void M{ordinal}() {{}}\n"));
    }
    body.push_str("}\n");
    write(source.path(), "Stubs.cs", &body);
    let mut options = options(destination.path());
    // The symbol metadata of 401 declarations alone exceeds this budget.
    options.partition_bytes = 64 * 1024;
    options.exclusions.max_file_bytes = 64 * 1024;
    options.dependencies = false;
    let output = build(source.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    let partitions: Vec<Vec<String>> = shards(&output)
        .map(|(reference, path)| {
            let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
            (0..reader.file_count())
                .map(|ordinal| {
                    let file = reader.file(ordinal);
                    if file.path() == "Stubs.cs" {
                        assert_eq!(file.symbols().len(), count + 1);
                        assert_eq!(file.content(), body.as_bytes());
                    }
                    file.path().to_owned()
                })
                .collect()
        })
        .collect();
    assert_eq!(partitions, [vec!["Stubs.cs"], vec!["a.txt", "z.txt"]]);
    assert_eq!(diagnostic_count(&output, "symbols-omitted"), 0);
    assert_eq!(diagnostic_count(&output, "file-omitted"), 0);
}

#[test]
fn text_file_just_under_the_partition_budget_builds_alone() {
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    // The content fits the budget; its spooled metadata (path and language) takes it over.
    let budget = 64 * 1024;
    let body = "x".repeat(budget - 50);
    write(source.path(), "data.txt", &body);
    write(source.path(), "notes.txt", "after");
    let mut options = options(destination.path());
    options.partition_bytes = budget;
    options.exclusions.max_file_bytes = budget as u64;
    options.dependencies = false;
    let output = build(source.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(output.manifest.diagnostic_counts(), []);
    let partitions: Vec<Vec<String>> = shards(&output)
        .map(|(reference, path)| {
            let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
            (0..reader.file_count())
                .map(|ordinal| reader.file(ordinal).path().to_owned())
                .collect()
        })
        .collect();
    assert_eq!(partitions, [vec!["data.txt"], vec!["notes.txt"]]);
}

#[test]
fn symbols_beyond_the_working_memory_are_omitted_and_text_stays_indexed() {
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    // Every qualified name repeats the 4,000-character namespace, so the symbol metadata is
    // about 250 times the content and its encoding exceeds the build's working memory.
    let mut body = format!("namespace N{};\nclass C {{\n", "a".repeat(4000));
    for ordinal in 0..1000 {
        body.push_str(&format!("void m{ordinal}(){{}}\n"));
    }
    body.push_str("}\n");
    write(source.path(), "Wide.cs", &body);
    let mut options = options(destination.path());
    options.partition_bytes = 1024 * 1024;
    options.exclusions.max_file_bytes = 1024 * 1024;
    options.dependencies = false;
    let output = build(source.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    let (reference, path) = shards(&output).next().unwrap();
    let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
    let file = reader.file(0);
    assert_eq!(file.path(), "Wide.cs");
    assert_eq!(file.content(), body.as_bytes());
    assert!(file.symbols().is_empty());
    assert_eq!(diagnostic_count(&output, "symbols-omitted"), 1);
}

#[test]
fn posting_dense_small_files_share_a_partition_cut_by_input_bytes() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let mut seed = 1u32;
    let body: Vec<u8> = (0..1100)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            b"abcdefghijklmnopqrstuvwxyz0123456789"[seed as usize % 36]
        })
        .collect();
    // More than a million distinct-per-file quadgram postings in one partition.
    let count = 1_048_576 / (body.len() - 3) + 1;
    for i in 0..count {
        std::fs::write(src.path().join(format!("f{i:04}.txt")), &body).unwrap();
    }
    let mut options = options(dest.path());
    options.partition_bytes = 8 * 1024 * 1024;
    options.dependencies = false;
    let out = build(src.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(shards(&out).count(), 1);
    assert_eq!(paths(&out).len(), count);
    let expected: Vec<_> = (0..count).map(|i| format!("f{i:04}.txt")).collect();
    assert_eq!(paths(&out), expected);
    options.partition_bytes = 512 * 1024;
    options.exclusions.max_file_bytes = 4096;
    let rebuilt = tempfile::tempdir().unwrap();
    options.output = rebuilt.path().to_owned();
    let split = build(src.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert!(split.artifacts.len() > 1);
    assert_eq!(paths(&split), expected);
}

#[test]
fn token_dense_files_close_partitions_at_the_entry_limit_and_a_denser_file_builds_alone() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    // Letters and digits alternating: every byte starts a distinct token key.
    let mut seed = 7u32;
    let mut dense = |len: usize| -> String {
        (0..len)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                if i % 2 == 0 {
                    char::from(b'a' + (seed % 26) as u8)
                } else {
                    char::from(b'0' + (seed % 10) as u8)
                }
            })
            .collect()
    };
    for i in 0..4 {
        write(src.path(), &format!("m{i}.txt"), &dense(600));
    }
    let big = dense(4000);
    write(src.path(), "x.txt", &big);
    let mut options = options(dest.path());
    // At most 2,048 entries per partition: three files of about 600 share one, the fourth starts
    // the next, and the file of about 4,000 builds alone though its input fits the budget.
    options.partition_bytes = 16 * 1024;
    options.exclusions.max_file_bytes = 16 * 1024;
    options.dependencies = false;
    let out = build(src.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(out.manifest.diagnostic_counts(), []);
    let partitions: Vec<Vec<String>> = shards(&out)
        .map(|(reference, path)| {
            let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
            (0..reader.file_count())
                .map(|ordinal| {
                    let file = reader.file(ordinal);
                    if file.path() == "x.txt" {
                        assert_eq!(file.content(), big.as_bytes());
                        assert!(reader.token_postings().posting_count() > 4000);
                    }
                    file.path().to_owned()
                })
                .collect()
        })
        .collect();
    assert_eq!(
        partitions,
        [
            vec!["m0.txt", "m1.txt", "m2.txt"],
            vec!["m3.txt"],
            vec!["x.txt"]
        ]
    );
}

#[test]
fn thousand_file_repo_builds_and_reopens() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    for d in 0..40 {
        for f in 0..25 {
            write(
                src.path(),
                &format!("src/module_{d}/handler_{f}.rs"),
                &format!("pub fn handler_{d}_{f}(x:u32)->u32 {{x}}\n"),
            );
        }
    }
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(paths(&out).len(), 1000);
    assert_eq!(modules(&out).len(), 40);
}

#[test]
fn all_modules_test_examples_and_space_filenames_are_retained() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    for i in 0..151 {
        write(
            src.path(),
            &format!("src/module_{i}/file with spaces.rs"),
            "fn unique_handler() {}\n",
        );
    }
    write(src.path(), "tests/example.rs", "fn test_handler() {}\n");
    write(src.path(), "examples/demo.rs", "fn demo() {}\n");
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let m = modules(&out);
    assert_eq!(m.len(), 153);
    assert!(m.contains(&("tests".to_owned(), ModuleCategory::Tests)));
    assert!(m.contains(&("examples".to_owned(), ModuleCategory::Other)));
    let spaces = module_postings(&out, ModuleField::Surface, "space");
    assert_eq!(spaces.len(), 151);
    assert!(spaces.iter().all(|(path, _)| path.starts_with("src/")));
}

#[test]
fn identical_inputs_produce_identical_artifacts_and_manifest() {
    let src = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    write(src.path(), "src/a.rs", "fn process() {}\n");
    write(
        src.path(),
        "Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\n[dependencies]\nserde='1'\n",
    );
    let x = build(
        src.path(),
        &options(a.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let y = build(
        src.path(),
        &options(b.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(x.manifest, y.manifest);
    assert_eq!(x.manifest_reference, y.manifest_reference);
    assert_eq!(
        std::fs::read(x.manifest_path).unwrap(),
        std::fs::read(y.manifest_path).unwrap()
    );
    for ((xr, xp), (yr, yp)) in x.artifacts.iter().zip(y.artifacts) {
        assert_eq!(xr, &yr);
        assert_eq!(xr.content(), &options(a.path()).content);
        assert_eq!(std::fs::read(xp).unwrap(), std::fs::read(yp).unwrap());
    }
}

fn shards(out: &BuildOutput) -> impl Iterator<Item = &(ArtifactReference, std::path::PathBuf)> {
    out.artifacts
        .iter()
        .filter(|(r, _)| r.kind() == ArtifactKind::Shard)
}

#[test]
fn empty_repositories_encode_every_enabled_empty_dataset() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    let o = options(outdir.path());
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Empty);
    assert_eq!(out.manifest.credentials(), DatasetStatus::Empty);
    assert_eq!(out.artifacts.len(), 3);
    let m: BuildManifest = corfedo_shard::decode_dataset(
        &std::fs::read(&out.manifest_path).unwrap(),
        &out.manifest_reference,
    )
    .unwrap();
    assert_eq!(m, out.manifest);
    assert_eq!(m.committed_at(), o.committed_at);
    assert!(paths(&out).is_empty());
}

#[test]
fn disabled_components_are_distinct_from_empty() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    let mut o = options(outdir.path());
    o.dependencies = false;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    // The shard and the credentials dataset, which every build writes.
    assert_eq!(out.artifacts.len(), 2);
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Disabled);
    assert_eq!(out.manifest.credentials(), DatasetStatus::Empty);
}

#[test]
fn partition_boundaries_cover_every_file_exactly_once() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    for i in 0..21 {
        write(src.path(), &format!("{i:02}.txt"), &"x".repeat(200));
    }
    let mut o = options(outdir.path());
    o.partition_bytes = 1024;
    o.exclusions.max_file_bytes = 512;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    let n = out
        .manifest
        .artifacts()
        .iter()
        .filter(|r| r.kind() == ArtifactKind::Shard)
        .count();
    assert!(n > 1);
    assert_eq!(paths(&out).len(), 21);
    for (i, r) in out
        .manifest
        .artifacts()
        .iter()
        .filter(|r| r.kind() == ArtifactKind::Shard)
        .enumerate()
    {
        let p = r.partition().unwrap();
        assert_eq!(p.ordinal(), i as u32);
        assert_eq!(p.count(), n as u32);
    }
}

#[test]
fn evidence_budgets_report_omissions_without_dropping_modules() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    for i in 0..125 {
        write(
            src.path(),
            &format!("src/m{i}/a.rs"),
            "use tokio::sync;\nfn process_item() {}\nfn handle_input() {}\n",
        );
    }
    let mut o = options(outdir.path());
    o.evidence_budget = corfedo_module_extract::EvidenceBudget {
        filenames: 0,
        identifiers: 0,
        imports: 0,
        concepts: 0,
    };
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(modules(&out).len(), 125);
    assert!(diagnostic_count(&out, "evidence-budget") >= 3 * 125);
}

#[test]
fn progress_uses_real_counters_and_cancellation_prevents_manifest() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    write(src.path(), "a.rs", "fn a() {}\n");
    write(src.path(), "b.rs", "fn b() {}\n");
    let cancel = Cancellation::default();
    let mut reports = Vec::new();
    let err = build(src.path(), &options(outdir.path()), &cancel, |p| {
        reports.push(p.clone());
        if p.files_read == 1 {
            cancel.cancel();
        }
    })
    .unwrap_err();
    assert!(err.to_string().contains("cancelled"));
    assert_eq!(reports.last().unwrap().files_read, 1);
    assert_eq!(reports.last().unwrap().bytes_read, 10);
    assert!(std::fs::read_dir(outdir.path()).unwrap().next().is_none());
}

#[test]
fn dependency_parse_failure_is_an_outcome_not_successful_empty_output() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    write(src.path(), "package.json", "{invalid");
    let out = build(
        src.path(),
        &options(outdir.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(out.manifest.dependencies(), DatasetStatus::Complete);
    let file = &deps(&out).files[0];
    assert_eq!(
        (file.outcome, file.code.as_deref()),
        (corfedo_deps::FileOutcome::Malformed, Some("syntax"))
    );
}

#[test]
fn syntax_recovery_is_explicit_and_retains_valid_symbols() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    write(src.path(), "a.rs", "fn valid() {}\nfn broken( {");
    let out = build(
        src.path(),
        &options(outdir.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert!(diagnostic_count(&out, "syntax-recovery") > 0);
    assert_eq!(
        module_postings(&out, ModuleField::Identifiers, "valid"),
        [(".".to_owned(), 1)]
    );
}

#[test]
fn successful_progress_reaches_exact_totals() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    write(src.path(), "a.rs", "fn a() {}\n");
    let mut reports = Vec::new();
    let out = build(
        src.path(),
        &options(outdir.path()),
        &Cancellation::default(),
        |p| reports.push(p.clone()),
    )
    .unwrap();
    let last = reports.last().unwrap();
    assert_eq!(last.phase, BuildPhase::Complete);
    assert_eq!(last.files_read, last.files_total);
    assert_eq!(last.symbols, 1);
    assert_eq!(last.artifacts_encoded, out.artifacts.len() as u64 + 1);
}

#[test]
fn local_utility_accepts_canonical_inputs() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let o = options(dest.path());
    let c = &o.content;
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_corfedo-index"))
        .args([
            src.path().to_str().unwrap(),
            dest.path().to_str().unwrap(),
            &c.tenant_id.to_string(),
            &c.repository_id.get().to_string(),
            &c.build.build_id.to_string(),
            &c.build.attempt.get().to_string(),
            c.revision.as_str(),
            &o.committed_at.to_string(),
            "local",
            &o.repository_name,
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(std::path::Path::new(String::from_utf8(result.stdout).unwrap().trim()).is_file());
}

#[test]
fn unsupported_source_grammar_retains_module_with_diagnostic() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "ui/View.vue",
        "<template><div>sample</div></template>\n",
    );
    let out = build(
        src.path(),
        &options(outdir.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(modules(&out).len(), 1);
    assert!(diagnostic_count(&out, "unsupported-language") > 0);
}

#[test]
fn complete_nested_symbol_geometry_and_parents() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "nested.rs",
        "mod app {struct Container; impl Container {fn execute() {}}}\n",
    );
    let out = build(
        src.path(),
        &options(outdir.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    let (r, p) = out
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == ArtifactKind::Shard)
        .unwrap();
    let reader = corfedo_shard::ShardReader::open(p, r).unwrap();
    let method = reader
        .file(0)
        .symbols()
        .map(|i| reader.symbol(i))
        .find(|s| s.name() == "execute")
        .unwrap();
    assert_eq!(method.kind(), corfedo_extract::SymbolType::Method);
    let parent = reader.symbol(reader.file(0).symbols().start + method.parent().unwrap());
    assert_eq!(parent.kind(), corfedo_extract::SymbolType::Impl);
}

#[test]
fn explicit_large_file_policy_retains_text_beyond_the_small_partition_profile() {
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    let mut bytes = vec![b'a'; 17 * 1024 * 1024];
    bytes.extend_from_slice(b" unique_tail_marker");
    std::fs::write(source.path().join("large.txt"), &bytes).unwrap();
    let mut options = options(destination.path());
    options.exclusions.max_file_bytes = corfedo_indexer::MAX_BUILD_FILE_BYTES as u64;
    options.partition_bytes = corfedo_indexer::MAX_PARTITION_BYTES;
    options.dependencies = false;
    let output = build(source.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(shards(&output).count(), 1);
    let (reference, path) = shards(&output).next().unwrap();
    let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
    assert_eq!(reader.file_count() as usize, 1);
    assert_eq!(reader.file(0).content(), bytes);
    assert_eq!(reader.mapped_bytes(), reference.size_bytes());
}

#[test]
fn declaration_dense_file_shares_a_partition_without_a_posting_limit() {
    let source = tempfile::tempdir().unwrap();
    let destination = tempfile::tempdir().unwrap();
    write(source.path(), "a.txt", "before");
    write(source.path(), "z.txt", "after");
    let prefix = "abcdefghijklmnopqrstuvwxyz0123456789_zyxwvutsrqponmlkjihgfedcba9876543210_";
    let count = 17_000;
    let mut body = String::new();
    for ordinal in 0..count {
        use std::fmt::Write;
        writeln!(body, "#define {prefix}{ordinal:05} {ordinal}").unwrap();
    }
    write(source.path(), "macros.h", &body);
    let mut options = options(destination.path());
    options.exclusions.max_file_bytes = MAX_BUILD_FILE_BYTES as u64;
    options.partition_bytes = MAX_PARTITION_BYTES;
    options.dependencies = false;
    let output = build(source.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    assert_eq!(shards(&output).count(), 1);
    let mut all_paths = Vec::new();
    for (reference, path) in shards(&output) {
        let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
        assert_eq!(reader.file_count(), 3);
        for ordinal in 0..reader.file_count() {
            all_paths.push(reader.file(ordinal).path().to_owned());
        }
        let file = reader.file(1);
        assert_eq!(file.symbols().len(), count);
        assert!(reader.symbol_postings().posting_count() > 1_048_576);
        assert_eq!(file.content(), body.as_bytes());
    }
    assert_eq!(all_paths, ["a.txt", "macros.h", "z.txt"]);
}

#[test]
fn upstream_csharp_syntax_errors_keep_searchable_source_and_diagnostics() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let body = "namespace Host { class C {\nint Value =>\n#if NET\n1;\n#else\n#error Unsupported target\n#endif\nvoid After() {}\n} }\n";
    write(src.path(), "src/Partial.cs", body);
    let out = build(
        src.path(),
        &options(dest.path()),
        &Cancellation::default(),
        |_| {},
    )
    .unwrap();
    assert_eq!(diagnostic_count(&out, "syntax-recovery"), 1);
    let (reference, path) = out
        .artifacts
        .iter()
        .find(|(r, _)| r.kind() == ArtifactKind::Shard)
        .unwrap();
    let reader = corfedo_shard::ShardReader::open(path, reference).unwrap();
    assert_eq!(reader.file(0).content(), body.as_bytes());
    assert!(
        reader
            .file(0)
            .symbols()
            .map(|i| reader.symbol(i))
            .all(|symbol| {
                let start = symbol.byte_range().start() as usize;
                let end = symbol.byte_range().end() as usize;
                body.get(start..end).is_some()
            })
    );
}

#[test]
fn partition_and_file_ordinals_follow_path_byte_order_across_a_build() {
    let src = tempfile::tempdir().unwrap();
    let outdir = tempfile::tempdir().unwrap();
    let names = [
        "a-b.txt",
        "a.b.txt",
        "a/b.txt",
        "A.txt",
        "Z/z.txt",
        "_x.txt",
        "é.txt",
        "z.txt",
        "a0.txt",
        "a/b/c.txt",
        "ab.txt",
    ];
    for (i, name) in names.iter().enumerate() {
        write(src.path(), name, &format!("{i}{}", "x".repeat(300)));
    }
    let mut o = options(outdir.path());
    o.partition_bytes = 1024;
    o.exclusions.max_file_bytes = 512;
    let out = build(src.path(), &o, &Cancellation::default(), |_| {}).unwrap();
    let mut shards: Vec<_> = out
        .artifacts
        .iter()
        .filter(|(r, _)| r.kind() == ArtifactKind::Shard)
        .collect();
    assert!(shards.len() > 2);
    shards.sort_by_key(|(r, _)| r.partition().unwrap().ordinal());
    let positions: Vec<_> = shards
        .iter()
        .flat_map(|(r, path)| {
            let reader = corfedo_shard::ShardReader::open(path, r).unwrap();
            let partition = r.partition().unwrap().ordinal();
            (0..reader.file_count())
                .map(|i| (partition, i, reader.file(i).path().to_owned()))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut expected: Vec<_> = names.iter().map(|n| n.to_string()).collect();
    expected.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    assert_eq!(
        positions
            .iter()
            .map(|(_, _, p)| p.clone())
            .collect::<Vec<_>>(),
        expected
    );
    assert!(
        positions
            .windows(2)
            .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
    );
}
