#!/usr/bin/env python3
"""Pack deterministic unsigned protocol bytes using the pinned SDK."""
from pathlib import Path
import subprocess
import time
import tomllib
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
feed = ROOT / "artifacts/packages"
feed.mkdir(parents=True, exist_ok=True)
subprocess.run(["dotnet", "pack", str(ROOT / "dotnet/Corfedo.Engine.Protocol/Corfedo.Engine.Protocol.csproj"),
                "--configuration", "Release", "--no-restore", "--output", str(feed)], check=True, cwd=ROOT)
package = feed / f"Corfedo.Engine.Protocol.{version}.nupkg"
# OPC relationships and metadata filenames contain random IDs. They carry no
# authority; canonicalize them and ZIP headers without altering assembly bytes.
with zipfile.ZipFile(package) as archive:
    files = {name: archive.read(name) for name in archive.namelist()}
if any(name.endswith(".signature.p7s") for name in files):
    raise SystemExit("Cannot canonicalize a signed package")
metadata = next(name for name in files if name.endswith(".psmdcp"))
canonical = "package/services/metadata/core-properties/corfedo.psmdcp"
files[canonical] = files.pop(metadata)
relationships = ET.fromstring(files["_rels/.rels"])
for number, relationship in enumerate(relationships):
    relationship.set("Id", f"R{number}")
    if relationship.get("Target") == "/" + metadata:
        relationship.set("Target", "/" + canonical)
files["_rels/.rels"] = ET.tostring(relationships, encoding="utf-8", xml_declaration=True)
# Entries carry the source commit's time: reproducible per revision, distinct between releases. NuGet extracts
# it as the file time, and copy-local steps compare time and size, so a fixed time hides a changed assembly.
committed = int(subprocess.check_output(["git", "log", "-1", "--format=%ct", "HEAD"], cwd=ROOT, text=True))
date_time = time.gmtime(committed)[:6]
with zipfile.ZipFile(package, "w", compression=zipfile.ZIP_STORED) as archive:
    for name, data in sorted(files.items()):
        info = zipfile.ZipInfo(name, date_time=date_time)
        info.create_system = 3
        info.external_attr = 0o100644 << 16
        archive.writestr(info, data)
print(package)
