#!/usr/bin/env python3
"""Check the crate graph against layers.toml (spec: "Architecture and dependency rules").

Usage: python3 scripts/check_layers.py [--metadata FILE]

Reads `cargo metadata --no-deps` (or FILE) and fails (exit 1) when an internal edge is
not allowed, a crate depends on a crate in its own or a higher layer, testkit is used
outside dev-dependencies, or a third-party crate is not on the crate's allowlist.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MODEL = "agenz-model"
TESTKIT = "agenz-testkit"
# The one allowed delivery -> delivery edge (D-25).
EXTRA_EDGES = {("agenz-cli", "agenz-server")}


def metadata(path: str | None) -> dict:
    if path:
        return json.loads(Path(path).read_text())
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(out.stdout)


def check(meta: dict, cfg: dict) -> list[str]:
    layers: dict[str, int] = cfg["layers"]
    crates: dict[str, dict] = cfg["crates"]
    baseline = set(cfg.get("baseline", []))
    dev_any = set(cfg.get("dev_any", []))
    members = {p["name"] for p in meta["packages"]}
    errors: list[str] = []

    for name in sorted(members - crates.keys()):
        errors.append(f"{name}: not listed in layers.toml")

    for pkg in meta["packages"]:
        name = pkg["name"]
        spec = crates.get(name)
        if spec is None:
            continue
        layer = layers[spec["layer"]]
        internal_ok = set(spec.get("internal", []))
        third_ok = baseline | set(spec.get("third_party", []))
        for dep in pkg["dependencies"]:
            dname = dep["name"]
            kind = dep["kind"] or "normal"
            if dname in members:
                if dname == TESTKIT:
                    if kind != "dev":
                        errors.append(f"{name}: {TESTKIT} may only be a dev-dependency")
                    continue
                if kind == "dev":
                    continue
                if dname == MODEL:
                    continue
                if dname not in internal_ok:
                    errors.append(f"{name} -> {dname}: internal edge not allowed (add it to `internal` if intended)")
                    continue
                dlayer = layers[crates[dname]["layer"]]
                if dlayer >= layer and (name, dname) not in EXTRA_EDGES:
                    errors.append(
                        f"{name} ({spec['layer']}) -> {dname} ({crates[dname]['layer']}): dependencies must point down a layer"
                    )
            else:
                allowed = third_ok | dev_any if kind == "dev" else third_ok
                if dname not in allowed:
                    errors.append(f"{name}: third-party `{dname}` ({kind}) is not on its allowlist")
        if spec["layer"] == "delivery":
            bad = [
                d["name"]
                for d in pkg["dependencies"]
                if d["name"] in members
                and (d["kind"] or "normal") != "dev"
                and d["name"] not in {"agenz", MODEL}
                and (name, d["name"]) not in EXTRA_EDGES
            ]
            for b in bad:
                errors.append(f"{name}: delivery crates depend only on the facade, not `{b}`")
    return sorted(set(errors))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--metadata", help="cargo metadata JSON file (default: run cargo)")
    args = ap.parse_args()
    cfg = tomllib.loads((ROOT / "layers.toml").read_text())
    errors = check(metadata(args.metadata), cfg)
    if errors:
        print("layer check failed:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1
    print(f"layer check ok ({len(cfg['crates'])} crates)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
