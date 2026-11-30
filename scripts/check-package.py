#!/usr/bin/env python3
"""Pack and validate the engine NuGet dependency in an external consumer."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import time
import subprocess
import tempfile
import tomllib
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser()
parser.add_argument("--update-lock", action="store_true", help="update the pinned consumer restore lock")
parser.add_argument("--package", type=Path, help="consume immutable release bytes instead of packing")
parser.add_argument("--sha256", help="required expected digest for --package")
parser.add_argument("--revision", help="required source revision for --package")
args = parser.parse_args()
version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]

def run(command, cwd=ROOT, env=None):
    print("+ " + " ".join(map(str, command)), flush=True)
    subprocess.run(list(map(str, command)), cwd=cwd, env=env, check=True)

run(["python3", ROOT / "scripts/check-version.py"] + (["--updating-consumer-lock"] if args.update_lock else []))
project = ROOT / "dotnet/Corfedo.Engine.Protocol/Corfedo.Engine.Protocol.csproj"
feed = ROOT / "artifacts/packages"
if args.package:
    if not args.sha256 or not args.revision or args.update_lock:
        raise SystemExit("Release consumption requires --sha256 and --revision, without --update-lock")
    package = args.package.resolve()
    if hashlib.sha256(package.read_bytes()).hexdigest() != args.sha256:
        raise SystemExit("Release package digest mismatch")
else:
    run(["dotnet", "restore", project, "--locked-mode"])
    run(["python3", ROOT / "scripts/pack-protocol.py"])
    package = feed / f"Corfedo.Engine.Protocol.{version}.nupkg"
with zipfile.ZipFile(package) as archive:
    names = archive.namelist()
    if not any(n == "lib/netstandard2.0/Corfedo.Engine.Protocol.dll" for n in names):
        raise SystemExit("Expected protocol assembly is missing")
    if any(n.endswith(".proto") or "Grpc.Tools" in n for n in names):
        raise SystemExit("Package must contain runtime bindings, not generation inputs")
    nuspec = ET.fromstring(archive.read("Corfedo.Engine.Protocol.nuspec"))
    license_node = next((e for e in nuspec.iter() if e.tag.endswith("license")), None)
    if license_node is None or license_node.get("type") != "file" or license_node.text != "LICENSE.md":
        raise SystemExit("Expected an embedded FSL license file in package metadata")
    for packaged, source in (("LICENSE.md", "LICENSE"), ("NOTICE", "NOTICE")):
        if packaged not in names or archive.read(packaged) != (ROOT / source).read_bytes():
            raise SystemExit(f"Package must include the current {source}")
    if args.package:
        repository = next(e for e in nuspec.iter() if e.tag.endswith("repository"))
        if repository.get("commit") != args.revision:
            raise SystemExit("Release package source revision mismatch")
    dependencies = [e.attrib["id"] for e in nuspec.iter() if e.tag.endswith("dependency")]
    if sorted(dependencies) != ["Google.Protobuf", "Grpc.Core.Api"]:
        raise SystemExit(f"Unexpected runtime dependencies: {dependencies}")

with tempfile.TemporaryDirectory(prefix="corfedo-package-") as tmp:
    tmp = Path(tmp)
    consumer = tmp / "consumer"
    source = ROOT / "tests/dotnet/Corfedo.Engine.Protocol.Tests"
    shutil.copytree(source, consumer, ignore=shutil.ignore_patterns("bin", "obj"))
    shutil.copy(ROOT / "global.json", tmp)
    local_feed = tmp / "feed"
    local_feed.mkdir()
    shutil.copy(package, local_feed)
    (tmp / "NuGet.Config").write_text("""<configuration>
  <packageSources><clear/><add key="engine" value="feed"/><add key="nuget" value="https://api.nuget.org/v3/index.json"/></packageSources>
  <packageSourceMapping><packageSource key="engine"><package pattern="Corfedo.Engine.Protocol"/></packageSource><packageSource key="nuget"><package pattern="*"/></packageSource></packageSourceMapping>
</configuration>""")
    env = dict(os.environ, NUGET_PACKAGES=str(tmp / "packages"), NUGET_HTTP_CACHE_PATH=str(tmp / "http-cache"))
    lock_path = consumer / "packages.lock.json"
    if args.update_lock:
        lock_path.unlink(missing_ok=True)
    elif lock_path.exists():
        lock = json.loads(lock_path.read_text())
        # The temporary consumer pins verified release bytes (or a development
        # candidate). Third-party dependency hashes remain locked in both modes.
        candidate_hash = base64.b64encode(hashlib.sha512(package.read_bytes()).digest()).decode()
        for framework in lock["dependencies"].values():
            engine = framework["Corfedo.Engine.Protocol"]
            if engine["resolved"] != version:
                raise SystemExit("Consumer lock version differs from engine version")
            engine["contentHash"] = candidate_hash
        lock_path.write_text(json.dumps(lock, indent=2) + "\n")
    else:
        raise SystemExit("Missing consumer lock; run --update-lock")
    run(["dotnet", "restore", consumer, "--configfile", tmp / "NuGet.Config"] + ([] if args.update_lock else ["--locked-mode"]), cwd=tmp, env=env)
    if args.update_lock:
        shutil.copy(consumer / "packages.lock.json", source / "packages.lock.json")
    run(["dotnet", "build", consumer, "--configuration", "Release", "--no-restore"], cwd=tmp, env=env)
    rust_input, csharp_output, echo_output = (tmp / n for n in ("rust", "csharp", "echo"))
    run(["cargo", "run", "--locked", "-p", "corfedo-protocol", "--example", "protocol-corpus", "--", "write", rust_input])
    run(["dotnet", "run", "--project", consumer, "--configuration", "Release", "--no-build", "--", rust_input, csharp_output, echo_output], cwd=tmp, env=env)
    for output in (csharp_output, echo_output):
        run(["cargo", "run", "--locked", "-p", "corfedo-protocol", "--example", "protocol-corpus", "--", "check", output])
    run(["cargo", "build", "--locked", "-p", "corfedo-host", "--example", "package_rpc_fixture"])
    fixture_info = tmp / "rpc-fixture.json"
    cargo_target = Path(json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=ROOT, text=True))["target_directory"])
    fixture_binary = cargo_target / "debug/examples/package_rpc_fixture"
    print(f"+ {fixture_binary} {fixture_info}", flush=True)
    fixture = subprocess.Popen([str(fixture_binary), str(fixture_info)], cwd=ROOT,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               text=True)
    stdout = stderr = ""
    try:
        deadline = time.monotonic() + 45
        while not fixture_info.exists():
            if fixture.poll() is not None:
                stdout, stderr = fixture.communicate()
                raise RuntimeError(f"Rust RPC fixture exited {fixture.returncode} before readiness\n{stdout}{stderr}")
            if time.monotonic() >= deadline:
                raise TimeoutError("Rust RPC fixture readiness timeout")
            time.sleep(0.05)
        run(["dotnet", "run", "--project", consumer, "--configuration", "Release",
             "--no-build", "--", "--rpc", fixture_info], cwd=tmp, env=env)
    finally:
        if fixture.stdin and not fixture.stdin.closed:
            fixture.stdin.close()
        try:
            fixture.wait(timeout=7)
        except subprocess.TimeoutExpired:
            fixture.terminate()
            try:
                fixture.wait(timeout=3)
            except subprocess.TimeoutExpired:
                fixture.kill()
                fixture.wait(timeout=3)
        if fixture.stdout and not fixture.stdout.closed:
            stdout += fixture.stdout.read()
            fixture.stdout.close()
        if fixture.stderr and not fixture.stderr.closed:
            stderr += fixture.stderr.read()
            fixture.stderr.close()
        if fixture.returncode and stdout:
            print(stdout, end="" if stdout.endswith("\n") else "\n", flush=True)
        if fixture.returncode and not stderr:
            stderr = f"Rust RPC fixture exited {fixture.returncode}"
        if stderr:
            print(stderr, end="" if stderr.endswith("\n") else "\n", flush=True)
    if fixture.returncode:
        raise RuntimeError(f"Rust RPC fixture exited {fixture.returncode}")
print("External package consumer, bidirectional wire corpus and .NET-to-Rust RPC passed")
