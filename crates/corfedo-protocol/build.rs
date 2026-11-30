use std::{env, path::PathBuf};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?)
        .join("../..")
        .canonicalize()?;
    let proto = root.join("proto");
    let names = [
        "common", "content", "query", "indexing", "indexer", "fleet", "node",
    ];
    let files: Vec<_> = names
        .iter()
        .map(|n| proto.join(format!("corfedo/engine/v1/{n}.proto")))
        .collect();
    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let mut config = tonic_prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    // The page is much larger than the response's other variants.
    config.boxed(".corfedo.engine.v1.SearchResponse.result.page");
    config.boxed(".corfedo.engine.v1.SearchResult.result.file");
    // Clone credentials and assignments (which carry the fingerprint key) implement a redacting Debug in this crate.
    // Build ids decode as views of the message buffer: an assignment snapshot names a build per
    // placement, and a request's pins carry up to 10,000 build ids in one field.
    config.bytes([
        ".corfedo.engine.v1.BuildAttemptIdentity.build_id",
        ".corfedo.engine.v1.BuildPins.build_ids",
    ]);
    config.skip_debug([
        ".corfedo.engine.v1.HttpBasicCredential",
        ".corfedo.engine.v1.BuildAssignment",
    ]);
    tonic_prost_build::configure()
        .build_client(true)
        .build_server(true)
        .file_descriptor_set_path(out.join("corfedo_engine_v1.bin"))
        .compile_with_config(
            config,
            &files,
            &[proto, protoc_bin_vendored::include_path()?],
        )?;
    Ok(())
}
