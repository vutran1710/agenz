"""Check every valid agent file in the repository against the JSON Schema of the format.

The schema (schema/agenz-v1.schema.json, a copy of crates/agenz/schema/) is written by
hand for editors and the website; the loader is what decides. This keeps the two from
drifting: every agent the loader accepts must also match the schema. The files are read
with PyYAML, so they also stay readable by common YAML 1.1 tools.

    uv run --with jsonschema --with pyyaml python scripts/check_schema.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

import jsonschema
import yaml

ROOT = Path(__file__).resolve().parent.parent
SCHEMA = ROOT / "schema/agenz-v1.schema.json"


def agent_files() -> list[Path]:
    found = [
        *ROOT.glob("conformance/agents/*.agent.yaml"),
        *ROOT.glob("conformance/agents/*/agent.yaml"),
        *ROOT.glob("examples/**/*.agent.yaml"),
        *ROOT.glob("examples/**/agent.yaml"),
        ROOT / "crates/agenz-cli/src/init.agent.yaml",
    ]
    return sorted(p for p in set(found) if "node_modules" not in p.parts)


def main() -> int:
    validator = jsonschema.Draft202012Validator(json.loads(SCHEMA.read_text()))
    files = agent_files()
    failed = 0
    for path in files:
        name = path.relative_to(ROOT)
        try:
            doc = yaml.safe_load(path.read_text())
        except yaml.YAMLError as e:
            failed += 1
            print(f"{name}: PyYAML cannot read it: {str(e).splitlines()[-1].strip()}")
            continue
        errors = sorted(validator.iter_errors(doc), key=lambda e: list(e.absolute_path))
        if errors:
            failed += 1
            for e in errors:
                print(f"{name}: {'/'.join(map(str, e.absolute_path)) or '(root)'}: {e.message}")
    print(f"{len(files) - failed}/{len(files)} agent files match {SCHEMA.relative_to(ROOT)}", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
