#!/usr/bin/env python3
"""Validate committed engine source in isolation and attest reproducible package bytes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser()
parser.add_argument("--revision", default="HEAD")
parser.add_argument("--output", type=Path, default=ROOT / "artifacts/release")
args = parser.parse_args()
revision = subprocess.check_output(["git", "rev-parse", "--verify", args.revision + "^{commit}"], cwd=ROOT, text=True).strip()
output = args.output.resolve()
output.mkdir(parents=True, exist_ok=True)
checks = []

def run(command, cwd, env):
    print("+ " + " ".join(map(str, command)), flush=True)
    subprocess.run(list(map(str, command)), cwd=cwd, env=env, check=True)

with tempfile.TemporaryDirectory(prefix="corfedo-release-") as temporary:
    temporary = Path(temporary)
    env = dict(os.environ, CI="true", CARGO_TARGET_DIR=str(temporary / "target"),
               NUGET_PACKAGES=str(temporary / "nuget"), NUGET_HTTP_CACHE_PATH=str(temporary / "http-cache"))
    def checkout(name):
        source = temporary / name
        run(["git", "clone", "--quiet", "--no-hardlinks", "--no-checkout", ROOT, source], ROOT, env)
        run(["git", "checkout", "--quiet", "--detach", revision], source, env)
        return source
    source = checkout("source")
    commands = [
        ["python3", "scripts/check-version.py"], ["python3", "scripts/check-layout.py"],
        ["cargo", "fmt", "--all", "--check"],
        ["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"],
        ["cargo", "build", "--workspace", "--locked"], ["cargo", "test", "--workspace", "--locked"],
        ["cargo", "clippy", "--workspace", "--all-targets", "--all-features", "--locked", "--", "-D", "warnings"],
        ["cargo", "build", "--workspace", "--all-features", "--locked"],
        ["cargo", "test", "--workspace", "--all-features", "--locked"],
        ["cargo", "test", "-p", "corfedo-search", "--bench", "serving", "--locked", "--", "1"],
        ["python3", "scripts/check-package.py"],
    ]
    for command in commands:
        run(command, source, env)
        checks.append({"command": command, "result": "passed"})
    version = tomllib.loads((source / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    name = f"Corfedo.Engine.Protocol.{version}.nupkg"
    package = source / "artifacts/packages" / name
    digest = hashlib.sha256(package.read_bytes()).hexdigest()
    # A second checkout changes absolute paths and timestamps. Its clean pack
    # must produce identical bytes, including DLL and source commit metadata.
    repeat = checkout("reproducibility")
    run(["dotnet", "restore", "dotnet/Corfedo.Engine.Protocol", "--locked-mode"], repeat, env)
    run(["python3", "scripts/pack-protocol.py"], repeat, env)
    if (repeat / "artifacts/packages" / name).read_bytes() != package.read_bytes():
        raise SystemExit("Package bytes differ between clean checkouts")
    checks.append({"command": ["independent-checkout-byte-comparison"], "result": "passed"})
    run(["python3", "scripts/check-package.py", "--package", package, "--sha256", digest, "--revision", revision], repeat, env)
    checks.append({"command": ["verified-immutable-package-consumer"], "result": "passed"})
    run(["cargo", "run", "--locked", "-p", "corfedo-protocol", "--example", "descriptor", "--", output / "corfedo.engine.v1.bin"], source, env)
    # The wire corpus check-package.py exchanged with the C# consumer, counted where it is written.
    corpus = temporary / "wire-corpus"
    run(["cargo", "run", "--locked", "-p", "corfedo-protocol", "--example", "protocol-corpus", "--", "write", corpus], source, env)
    wire_cases = len(list(corpus.glob("*.bin")))
    shutil.copyfile(package, output / name)
    for notice in ("LICENSE", "NOTICE"):
        shutil.copyfile(source / notice, output / notice)
    (output / "release.json").write_text(json.dumps({"package": name, "version": version, "source_revision": revision,
        # The release workflow publishes to nuget.org, the feed consumers restore from, and mirrors to GitHub Packages.
        "sha256": digest, "feed": "https://api.nuget.org/v3/index.json",
        "mirror_feed": "https://nuget.pkg.github.com/corfedo/index.json",
        "indexer_protocol_versions": [1], "search_protocol_versions": [1, 2], "supported_artifact_formats": [1], "wire_cases": wire_cases,
        "checks": checks}, indent=2) + "\n")
print(f"Validated committed revision {revision}; reproducible package SHA-256 {digest}")
