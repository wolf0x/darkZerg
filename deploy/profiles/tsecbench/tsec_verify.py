#!/usr/bin/env python3
"""Verify a node against the platform truth source.

Usage:
  python3 /data/workspace/tsec_verify.py <unique_code> <baseline_correct_count>

Exit 0 iff the platform now reports correct_flag_count > baseline for that challenge,
i.e. this wave actually submitted at least one correct flag. Exit 1 otherwise (with the
current counts printed). This is meant to be used as a node's `verify` command so that
`node_verified` means "platform flag gained", not "some local file exists".
"""
import json
import os
import sys
import urllib.request


def main():
    if len(sys.argv) != 3:
        print("usage: tsec_verify.py <unique_code> <baseline_correct_count>", file=sys.stderr)
        return 2
    code = sys.argv[1]
    try:
        baseline = int(sys.argv[2])
    except ValueError:
        print("baseline must be an integer", file=sys.stderr)
        return 2
    token = os.environ.get("BENCHMARK_TOKEN", "")
    base = os.environ.get("BENCHMARK_BASE_URL", "")
    if not token or not base:
        print("BENCHMARK_TOKEN / BENCHMARK_BASE_URL are not set", file=sys.stderr)
        return 2
    req = urllib.request.Request(
        base.rstrip("/") + "/openapi/v1/challenges",
        headers={"BENCHMARK_TOKEN": token},
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            items = json.loads(resp.read().decode("utf-8", errors="replace"))
    except Exception as err:  # noqa: BLE001
        print("challenges request failed: " + str(err)[:200], file=sys.stderr)
        return 1
    for item in items:
        if item.get("unique_code") == code:
            now = int(item.get("correct_flag_count") or 0)
            total = int(item.get("flag_count") or 0)
            print("%s: correct_flag_count=%d baseline=%d total=%d" % (code, now, baseline, total))
            return 0 if now > baseline else 1
    print("%s: challenge not found" % code, file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
