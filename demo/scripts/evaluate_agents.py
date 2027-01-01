#!/usr/bin/env python3
"""Benchmark the deterministic, isolated Rune CLI and MCP fixture suite."""
import argparse
import collections
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]
MARKER = "ZINC_AGENT_METRIC "
TEST = "v060_sale_e2e"


def summarize(records):
    elapsed = sorted(item["duration_us"] for item in records)

    def percentile(q):
        return elapsed[math.ceil(q * len(elapsed)) - 1] / 1000 if elapsed else None

    return {
        "calls": len(records),
        "successes": sum(item["ok"] for item in records),
        "expected_refusals": sum(not item["ok"] for item in records),
        "response_bytes": sum(item["bytes"] for item in records),
        "elapsed_ms": sum(elapsed) / 1000,
        "p50_ms": percentile(0.50),
        "p95_ms": percentile(0.95),
    }


def evaluate(offline, test_binary):
    cmd = ["cargo", "test", "--locked"]
    if offline:
        cmd.append("--offline")
    cmd += ["--features", "mcp", "--test", TEST, "--"]
    if test_binary:
        cmd = [str(test_binary.resolve())]
    cmd += ["rune_workflows::", "--nocapture", "--test-threads=1"]
    # Keep cargo logs and test diagnostics out of benchmark reports. The marker
    # contains only checked results. A failed assertion invalidates the run.
    result = subprocess.run(
        cmd, cwd=ROOT, env={**os.environ, "ZINC_AGENT_EVAL": "1"},
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    if result.returncode:
        raise SystemExit("Fixture failed. Run directly for diagnostics: " + " ".join(cmd))
    rows = []
    for line in result.stdout.splitlines():
        if MARKER in line:
            row = json.loads(line.split(MARKER, 1)[1])
            if (
                row["transport"] not in {"cli", "mcp"}
                or not re.fullmatch(r"[a-z -]{1,40}", row["command"])
                or type(row["ok"]) is not bool
                or type(row["duration_us"]) is not int
                or type(row["bytes"]) is not int
            ):
                raise SystemExit("Unexpected benchmark record")
            rows.append(row)
    for transport in ["cli", "mcp"]:
        outcomes = {(r["command"], r["ok"]) for r in rows if r["transport"] == transport}
        if not {("rune sendable", True), ("rune send", True), ("rune send", False)} <= outcomes:
            raise SystemExit(f"Missing {transport} coverage. Refusing to report partial results.")
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=1)
    parser.add_argument("--offline", action="store_true", help="Use cached cargo dependencies only")
    parser.add_argument("--test-binary", type=Path, help="Use your prebuilt MCP v060_sale_e2e test executable")
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    calls = []
    for run in range(args.runs):
        print(f"Running mocked Rune workflows {run + 1}/{args.runs}", file=sys.stderr)
        calls.extend(evaluate(args.offline, args.test_binary))
    groups = collections.defaultdict(list)
    for call in calls:
        groups[call["transport"], call["command"], call["ok"]].append(call)
    report = {
        "suite": "rune_workflows",
        "runs": args.runs,
        "totals": summarize(calls),
        "results": [
            {
                "transport": transport,
                "command": command,
                "expected": "success" if ok else "refusal",
                **summarize(records),
            }
            for (transport, command, ok), records in sorted(groups.items())
        ],
    }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
