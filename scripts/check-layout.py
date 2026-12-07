#!/usr/bin/env python3
"""Check engine schema ownership and core dependency boundaries."""
from pathlib import Path
import re
import tomllib
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
expected = {"common", "content", "query", "indexing", "indexer", "fleet", "node"}
protos = list((ROOT / "proto").rglob("*.proto"))
assert {p.stem for p in protos} == expected and len(protos) == 7
for path in protos:
    text = path.read_text()
    assert path.parent == ROOT / "proto/corfedo/engine/v1"
    assert 'package corfedo.engine.v1;' in text
    assert 'option csharp_namespace = "Corfedo.Engine.Protocol.V1";' in text
    assert not re.search(r"\b(repo_id|job_id|run_id|epoch|repo_numeric_id)\b", text)
project = ET.parse(ROOT / "dotnet/Corfedo.Engine.Protocol/Corfedo.Engine.Protocol.csproj")
assert {Path(p.attrib["Include"]).stem for p in project.findall(".//Protobuf")} == expected
for name in ("corfedo-model", "corfedo-query", "corfedo-tokenizer", "corfedo-extract", "corfedo-deps", "corfedo-module-extract", "corfedo-shard", "corfedo-storage", "corfedo-indexer", "corfedo-scoring", "corfedo-compaction", "corfedo-search", "corfedo-discovery"):
    manifest = tomllib.loads((ROOT / "crates" / name / "Cargo.toml").read_text())
    assert not any(re.search(r"prost|tonic|protocol|corfedo-(?:runtime|host)", dep) for dep in manifest["dependencies"])
module_manifest = tomllib.loads((ROOT / "crates/corfedo-module-extract/Cargo.toml").read_text())
assert "corfedo-discovery" not in module_manifest["dependencies"]
for path in (ROOT / "crates").rglob("*.rs"):
    if "src" in path.relative_to(ROOT / "crates").parts:
        assert not re.search(r"#\[(?:tokio::)?test\b|mod tests\b", path.read_text()), path
for directory in ("crates", "proto", "dotnet", ".github"):
    for path in (ROOT / directory).rglob("*"):
        if path.is_file() and not {"bin", "obj", "__pycache__"}.intersection(path.parts):
            text = path.read_text()
            assert "../corfedo-search/proto" not in text and "../corfedo-platform" not in text, path
print("Seven owned schemas, isolated domain crates, separate tests and repository-local paths verified")

host = tomllib.loads((ROOT / "crates/corfedo-host/Cargo.toml").read_text())
assert [item["name"] for item in host["bin"]] == ["corfedo-engine"]
assert "corfedo-runtime" in host["dependencies"]
assert (ROOT / "crates/corfedo-host/src/indexer/mod.rs").exists() and (ROOT / "crates/corfedo-host/src/search/mod.rs").exists()
assert list((ROOT / "crates").glob("*/build.rs")) == [ROOT / "crates/corfedo-protocol/build.rs"]
print("Single engine binary hosting both roles and single protobuf generation owner verified")

# release.json states the protocol versions as literals; they are the corfedo-protocol constants.
protocol = (ROOT / "crates/corfedo-protocol/src/lib.rs").read_text()
release = (ROOT / "scripts/check-release.py").read_text()
for role in ("indexer", "search"):
    versions = re.search(rf"pub const {role.upper()}_PROTOCOL_VERSIONS: &\[u32\] = &(\[[0-9, ]*\]);", protocol)
    assert versions and f'"{role}_protocol_versions": {versions.group(1)}' in release, role
print("Release metadata protocol versions equal the corfedo-protocol constants")
