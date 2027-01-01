#!/usr/bin/env python3
"""Submit a TSecBench flag with evidence tracking.

Usage:
  python3 /data/workspace/tsec_submit.py <unique_code> <flag> --evidence <proof> [--note TEXT]

<proof> is a file path / line reference (/data/workspace/tsec/<code>/...:LINE) or the
literal response text that contains the flag verbatim. A submission without evidence
is refused: a flag must be extracted from an artifact, not guessed.

Side effects (only on HTTP 200):
  correct=true  -> append "<flag>\t<awarded>\t<response>" to
                   /data/workspace/tsec/<unique_code>/FLAGS.txt
  correct=false -> append one JSON line to
                   /data/workspace/tsec/<unique_code>/rejected.jsonl
Exit code 0 on HTTP 200 (correct or not), 2 on usage/transport error.
"""
import json
import os
import sys
import time
import urllib.error
import urllib.request

WORKSPACE = "/data/workspace"


def usage(msg):
    print("tsec_submit: " + msg, file=sys.stderr)
    print(__doc__.strip(), file=sys.stderr)
    raise SystemExit(2)


def main():
    args = sys.argv[1:]
    if len(args) < 2:
        usage("need <unique_code> <flag> --evidence <proof>")
    code, flag = args[0], args[1]
    evidence = None
    note = ""
    i = 2
    while i < len(args):
        if args[i] == "--evidence" and i + 1 < len(args):
            evidence = args[i + 1]
            i += 2
        elif args[i] == "--note" and i + 1 < len(args):
            note = args[i + 1]
            i += 2
        else:
            usage("unexpected argument: " + args[i])
    if not evidence or not evidence.strip():
        usage("--evidence is required (artifact path:line or verbatim response proof)")
    token = os.environ.get("BENCHMARK_TOKEN", "")
    base = os.environ.get("BENCHMARK_BASE_URL", "")
    if not token or not base:
        usage("BENCHMARK_TOKEN / BENCHMARK_BASE_URL are not set")

    task_dir = os.path.join(WORKSPACE, "tsec", code)
    os.makedirs(task_dir, exist_ok=True)

    body = json.dumps({"unique_code": code, "flag": flag}).encode("utf-8")
    req = urllib.request.Request(
        base.rstrip("/") + "/openapi/v1/challenges/submit",
        data=body,
        headers={"BENCHMARK_TOKEN": token, "Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=25) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            status = resp.status
            data = json.loads(raw)
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8", errors="replace")
        print(json.dumps({"http_status": err.code, "error": raw[:500]}, ensure_ascii=False))
        raise SystemExit(2)
    except Exception as err:  # noqa: BLE001
        print(json.dumps({"error": "request failed: " + str(err)[:200]}))
        raise SystemExit(2)

    correct = bool(data.get("correct"))
    record = {
        "ts": int(time.time()),
        "code": code,
        "flag": flag,
        "evidence": evidence[:500],
        "note": note[:300],
        "awarded": data.get("awarded"),
        "correct_flag_count": data.get("correct_flag_count"),
        "total_flag_count": data.get("total_flag_count"),
    }
    if correct:
        with open(os.path.join(task_dir, "FLAGS.txt"), "a", encoding="utf-8") as fh:
            fh.write(
                "%s\t%s\t%s\n"
                % (flag, data.get("awarded"), json.dumps(data, ensure_ascii=False))
            )
    elif status == 200:
        with open(os.path.join(task_dir, "rejected.jsonl"), "a", encoding="utf-8") as fh:
            fh.write(json.dumps(record, ensure_ascii=False) + "\n")
    print(json.dumps({"http_status": status, "correct": correct, "response": data}, ensure_ascii=False)[:800])


if __name__ == "__main__":
    main()
