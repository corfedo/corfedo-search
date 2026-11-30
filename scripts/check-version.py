#!/usr/bin/env python3
"""Validate coordinated engine package and release versions."""
import argparse
import os
import json
from pathlib import Path
import re
import tomllib
import xml.etree.ElementTree as ET

parser = argparse.ArgumentParser()
parser.add_argument("--updating-consumer-lock", action="store_true")
args = parser.parse_args()

ROOT = Path(__file__).resolve().parents[1]
version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", version):
    raise SystemExit("Invalid engine release version")
consumer = ROOT / "tests/dotnet/Corfedo.Engine.Protocol.Tests/Corfedo.Engine.Protocol.Tests.csproj"
reference = ET.parse(consumer).find(".//PackageReference[@Include='Corfedo.Engine.Protocol']")
if reference is None or reference.attrib["Version"] != f"[{version}]":
    raise SystemExit("Consumer PackageReference must pin the Cargo workspace version")
if not args.updating_consumer_lock:
    lock = json.loads(consumer.with_name("packages.lock.json").read_text())
    for dependencies in lock["dependencies"].values():
        engine = dependencies["Corfedo.Engine.Protocol"]
        if engine["resolved"] != version or engine["requested"] != f"[{version}, {version}]":
            raise SystemExit("Consumer lock must pin the Cargo workspace version")
if os.environ.get("GITHUB_REF_TYPE") == "tag" and os.environ.get("GITHUB_REF_NAME") != f"v{version}":
    raise SystemExit("Release tag must equal v + Cargo workspace version")
print(version)
