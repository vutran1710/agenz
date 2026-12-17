#!/usr/bin/env python3
"""Set or check the release version everywhere it is written.

    python3 scripts/set_version.py 0.2.0          # set it
    python3 scripts/set_version.py --check v0.2.0 # exit 1 unless every file says 0.2.0
    python3 scripts/set_version.py --show         # print the current version(s)

One version covers the Rust workspace (and through it the PyPI package, whose version
maturin reads from Cargo) and the npm package `agenz`.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = ROOT / "Cargo.toml"
NODE = ROOT / "bindings" / "node" / "package.json"
NODE_LOCK = ROOT / "bindings" / "node" / "package-lock.json"

SEMVER = re.compile(r"^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$")
WORKSPACE_VERSION = re.compile(r'(\[workspace\.package\][^\[]*?\nversion = ")([^"]+)(")', re.S)
INTERNAL_DEP = re.compile(r'^(agenz[\w-]* = \{ path = "[^"]+", version = ")([^"]+)(" \})$', re.M)


def current() -> dict[str, str]:
    cargo = CARGO.read_text()
    m = WORKSPACE_VERSION.search(cargo)
    found = {"Cargo.toml [workspace.package]": m.group(2) if m else "?"}
    for dep in INTERNAL_DEP.finditer(cargo):
        found[f"Cargo.toml {dep.group(1).split(' ')[0]}"] = dep.group(2)
    found["bindings/node/package.json"] = json.loads(NODE.read_text())["version"]
    lock = json.loads(NODE_LOCK.read_text())
    found["bindings/node/package-lock.json"] = lock["version"]
    found["bindings/node/package-lock.json packages[\"\"]"] = lock["packages"][""]["version"]
    return found


def set_version(v: str) -> None:
    cargo = CARGO.read_text()
    cargo, n = WORKSPACE_VERSION.subn(lambda m: m.group(1) + v + m.group(3), cargo)
    if n != 1:
        sys.exit("could not find [workspace.package] version in Cargo.toml")
    cargo = INTERNAL_DEP.sub(lambda m: m.group(1) + v + m.group(3), cargo)
    CARGO.write_text(cargo)

    pkg = json.loads(NODE.read_text())
    pkg["version"] = v
    NODE.write_text(json.dumps(pkg, indent=2) + "\n")
    lock = json.loads(NODE_LOCK.read_text())
    lock["version"] = v
    lock["packages"][""]["version"] = v
    NODE_LOCK.write_text(json.dumps(lock, indent=2) + "\n")

    # Refresh the workspace members' entries in Cargo.lock.
    subprocess.run(["cargo", "update", "--workspace", "--offline"], cwd=ROOT, check=False)


def main(argv: list[str]) -> int:
    if argv in ([], ["--show"]):
        for where, v in current().items():
            print(f"{v:12} {where}")
        return 0
    if len(argv) == 2 and argv[0] == "--check":
        want = argv[1].removeprefix("refs/tags/").removeprefix("v")
        bad = {k: v for k, v in current().items() if v != want}
        for where, v in bad.items():
            print(f"version mismatch: {where} is {v}, the tag says {want}", file=sys.stderr)
        if bad:
            print("run: python3 scripts/set_version.py " + want, file=sys.stderr)
            return 1
        print(f"all versions are {want}")
        return 0
    if len(argv) == 1 and SEMVER.match(argv[0].removeprefix("v")):
        set_version(argv[0].removeprefix("v"))
        return main(["--show"])
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
