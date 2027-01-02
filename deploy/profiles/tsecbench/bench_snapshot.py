#!/usr/bin/env python3
"""Append a compact platform snapshot every N seconds for post-run analysis.

Usage (in the sandbox, token comes from the environment):
  python3 /data/workspace/bench_snapshot.py [--interval 60] [--out PATH]

Each line of the output is one JSON object:
  {"ts": <epoch>, "n": <challenges>, "correct": <flags>, "total": <flags>,
   "solved": <challenges with all flags>, "containers": [<codes>],
   "rows": [[code, difficulty, correct, total, container_status], ...]}
Failures are recorded as {"ts": ..., "error": "..."} and never stop the loop.
"""
import argparse
import json
import os
import signal
import sys
import time
import urllib.request

DEFAULT_OUT = "/data/workspace/.bench/snapshots.jsonl"


def fetch(base, token, timeout=20):
    req = urllib.request.Request(
        base.rstrip("/") + "/openapi/v1/challenges",
        headers={"BENCHMARK_TOKEN": token},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8", errors="replace"))


def summarize(data):
    rows = []
    correct = total = solved = 0
    containers = []
    for ch in data if isinstance(data, list) else []:
        code = str(ch.get("unique_code") or "")
        c = int(ch.get("correct_flag_count") or 0)
        t = int(ch.get("flag_count") or 0)
        status = str(ch.get("container_status") or "")
        rows.append([code, str(ch.get("difficulty") or ""), c, t, status])
        correct += c
        total += t
        if t and c >= t:
            solved += 1
        if status in ("running", "started", "starting", "active"):
            containers.append(code)
    return {
        "n": len(rows),
        "correct": correct,
        "total": total,
        "solved": solved,
        "containers": containers,
        "rows": rows,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--interval", type=float, default=float(os.environ.get("ZERG_SNAPSHOT_INTERVAL", "60")))
    ap.add_argument("--out", default=os.environ.get("ZERG_SNAPSHOT_OUT", DEFAULT_OUT))
    args = ap.parse_args()

    token = os.environ.get("BENCHMARK_TOKEN", "")
    base = os.environ.get("BENCHMARK_BASE_URL", "")
    if not token or not base:
        print("BENCHMARK_TOKEN and BENCHMARK_BASE_URL must be set", file=sys.stderr)
        return 2
    out = os.path.expanduser(args.out)
    parent = os.path.dirname(out)
    if parent:
        os.makedirs(parent, exist_ok=True)

    stop = {"flag": False}

    def on_signal(_signum, _frame):
        stop["flag"] = True

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)

    while not stop["flag"]:
        started = time.time()
        rec = {"ts": int(started)}
        try:
            rec.update(summarize(fetch(base, token)))
        except Exception as err:  # noqa: BLE001
            rec["error"] = ("%s: %s" % (type(err).__name__, err))[:200]
        try:
            with open(out, "a", encoding="utf-8") as fh:
                fh.write(json.dumps(rec, ensure_ascii=False) + "\n")
                fh.flush()
        except OSError as err:
            print("write failed: %s" % err, file=sys.stderr)
        elapsed = time.time() - started
        nap = max(0.5, args.interval - elapsed)
        while nap > 0 and not stop["flag"]:
            time.sleep(min(nap, 1.0))
            nap -= 1.0
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
