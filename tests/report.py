"""Combine host controls, preserving every attempt and alternative configuration."""

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path

from matrix import inventory


def index(row):
    return row["host"], row["runtime"], row["mode"]


def collect(inputs):
    rows = {index(row): row for row in inventory()}
    for row in rows.values():
        for variant in row["variants"].values():
            variant["attempts"] = []
    sources = []
    for path, alternative in inputs:
        data = path.read_bytes()
        result = json.loads(data)
        source_id = len(sources)
        sources.append(
            dict(
                file=str(path),
                sha256=hashlib.sha256(data).hexdigest(),
                alternative=alternative,
                **{key: result[key] for key in ("host", "os", "arch", "binary", "uid")},
            )
        )
        seen = set()
        for row in result["results"]:
            key = index(row)
            if (
                key not in rows
                or key in seen
                or row["variants"].keys() != rows[key]["variants"].keys()
            ):
                raise ValueError(f"{path} has unexpected or repeated entry {key}")
            seen.add(key)
            for lang, outcome in row["variants"].items():
                if outcome.get("missing") == "unexercised configuration":
                    continue
                if row["host"] != result["host"] or not result["binary"]:
                    raise ValueError(f"{path} has no matching host or binary for {key}")
                runtime = row["runtime"]
                if outcome.get("smoke") and runtime in ("python", "pypy"):
                    expected = "CPython" if runtime == "python" else "PyPy"
                    if outcome.get("configuration", {}).get("implementation") != expected:
                        raise ValueError(f"{path} lacks interpreter confirmation for {key}")
                rows[key]["variants"][lang]["attempts"].append(
                    {"source": source_id, "evidence": outcome}
                )
    statuses = Counter()
    modes = Counter()
    pairs = set()
    for (host, runtime, _), row in rows.items():
        pairs.add((host, runtime))
        for variant in row["variants"].values():
            attempts = variant["attempts"]
            primary = [a for a in attempts if not sources[a["source"]]["alternative"]]
            last = primary[-1]["evidence"] if primary else {}
            state = "passed" if last.get("smoke") else last.get("support", "unexercised")
            variant["latest_primary_smoke"] = state
            variant["alternative_smoke_passed"] = any(
                a["evidence"].get("smoke") and sources[a["source"]]["alternative"] for a in attempts
            )
            statuses[state] += 1
        complete = all(v["latest_primary_smoke"] == "passed" for v in row["variants"].values())
        modes["all_variants_passed" if complete else "incomplete"] += 1
    return {
        "scope": "latest primary smoke per variant in input order. all attempts retained. no complete support claim",
        "pairs": len(pairs),
        "pair_modes": len(rows),
        "modes": dict(modes),
        "primary_variants": dict(statuses),
        "alternative_only_passes": sum(
            v["alternative_smoke_passed"] and v["latest_primary_smoke"] != "passed"
            for row in rows.values()
            for v in row["variants"].values()
        ),
        "sources": sources,
        "results": list(rows.values()),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", nargs="+", type=Path)
    parser.add_argument(
        "--alternative",
        nargs=2,
        metavar=("DESCRIPTION", "FILE"),
        action="append",
        default=[],
        help="keep a different execution environment separate from primary controls",
    )
    args = parser.parse_args()
    if any(not name.strip() for name, _ in args.alternative):
        parser.error("alternative controls require a description")
    inputs = [(path, None) for path in args.inputs]
    inputs.extend((Path(path), description) for description, path in args.alternative)
    print(json.dumps(collect(inputs), indent=2))


if __name__ == "__main__":
    main()
