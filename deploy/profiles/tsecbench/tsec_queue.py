#!/usr/bin/env python3
"""Generate the arbiter's generic task queue from the platform challenge list.

Usage (inside the sandbox; credentials come from env, never printed):
  python3 /data/workspace/tsec_queue.py

Writes $ZERG_CONTROLLER_QUEUE (default /data/workspace/.zerg/queue.jsonl), one
JSON object per line: {"id","title","online","flags","notes_dir"}.
`online` marks tasks that occupy one of the limited target containers.
Override with ZERG_QUEUE_OFFLINE_CODES (comma-separated unique_code list).
Already solved challenges (correct_flag_count >= flag_count) are skipped.
"""
import json
import os
import sys
import urllib.request

DEFAULT_OUT = "/data/workspace/.zerg/queue.jsonl"
DIFFICULTY_RANK = {"easy": 0, "medium": 1, "hard": 2}


def main():
    token = os.environ.get("BENCHMARK_TOKEN", "")
    base = os.environ.get("BENCHMARK_BASE_URL", "")
    if not token or not base:
        print("BENCHMARK_TOKEN and BENCHMARK_BASE_URL must be set", file=sys.stderr)
        return 2
    req = urllib.request.Request(
        base.rstrip("/") + "/openapi/v1/challenges",
        headers={"BENCHMARK_TOKEN": token},
    )
    with urllib.request.urlopen(req, timeout=25) as resp:
        data = json.loads(resp.read().decode("utf-8", errors="replace"))
    rows = data if isinstance(data, list) else []
    offline = {c.strip() for c in os.environ.get("ZERG_QUEUE_OFFLINE_CODES", "").split(",") if c.strip()}
    tasks = []
    for ch in rows:
        if not isinstance(ch, dict):
            continue
        code = str(ch.get("unique_code") or "").strip()
        if not code:
            continue
        flags = max(1, int(ch.get("flag_count") or 1))
        correct = int(ch.get("correct_flag_count") or 0)
        if correct >= flags:
            continue
        status = str(ch.get("container_status") or "").strip().lower()
        online = (code not in offline and status != "offline"
                  and ch.get("requires_container") is not False)
        tasks.append({
            "id": code,
            "title": str(ch.get("title") or ch.get("name") or code)[:120],
            "online": online,
            "flags": flags,
            "notes_dir": "/data/workspace/tsec/" + code,
            "brief": str(ch.get("description") or "")[:1200],
            "_difficulty": str(ch.get("difficulty") or "").strip().lower(),
        })
    tasks.sort(key=lambda t: (DIFFICULTY_RANK.get(t["_difficulty"], 3),
                              -int(t["flags"]), t["id"]))
    out = os.environ.get("ZERG_CONTROLLER_QUEUE", DEFAULT_OUT)
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w", encoding="utf-8") as fh:
        for t in tasks:
            t.pop("_difficulty", None)
            fh.write(json.dumps(t, ensure_ascii=False) + "\n")
    print("queue: %d tasks, %d online -> %s" %
          (len(tasks), sum(1 for t in tasks if t["online"]), out))
    return 0


if __name__ == "__main__":
    sys.exit(main())
