#!/usr/bin/env python3
"""Report a Zerg run from its saved data and check the concurrency experiment.

Inputs (all optional except the root directory):
  ROOT/sessions/**/*.jsonl
  ROOT/workspace/.rpi/orchestrator-trace/orchestrator-trace.jsonl
  ROOT/workspace/.rpi/orchestrator-trace/sessions/**/*.jsonl
  ROOT/workspace/.bench/snapshots.jsonl          (from bench_snapshot.py)
  ROOT/workspace/**/RESULT.md, rejected.jsonl

Examples:
  python3 scripts/bench_report.py .cache/run-20270102
  python3 scripts/bench_report.py ROOT --raw 23900 --score 70.71 \
      --min-tok-per-hour 57 --max-long-tool-share 0.30 --max-parallel 6
"""
import argparse
import json
import os
import re
import statistics
import sys
from collections import Counter

TRANSPORT_RE = re.compile(
    r"transport error|dns error|error sending request|connection (?:reset|refused)|timed out",
    re.I,
)
PLAYBOOK_RE = re.compile(r"playbooks/[A-Za-z0-9._/-]+")


def find_jsonl(root):
    out = []
    if not root or not os.path.isdir(root):
        return out
    for dirpath, _dirs, files in os.walk(root):
        for f in files:
            if f.endswith(".jsonl") and not f.endswith(".progress.jsonl"):
                out.append(os.path.join(dirpath, f))
    return sorted(out)


def parse_session(path):
    s = {
        "file": path, "calls": 0, "input": 0, "output": 0, "cacheRead": 0,
        "cacheWrite": 0, "total": 0, "first": None, "last": None,
        "fail_total": 0, "fail_transport": 0, "playbook_reads": 0,
    }
    playbooks = Counter()
    for line in open(path, encoding="utf-8", errors="replace"):
        line = line.strip()
        if not line:
            continue
        if "playbooks/" in line:
            for m in PLAYBOOK_RE.findall(line):
                playbooks[m] += 1
            s["playbook_reads"] += 1
        try:
            r = json.loads(line)
        except Exception:
            continue
        ts = r.get("timestamp")
        if isinstance(ts, (int, float)):
            s["first"] = ts if s["first"] is None else min(s["first"], ts)
            s["last"] = ts if s["last"] is None else max(s["last"], ts)
        m = r.get("message")
        if isinstance(m, dict) and m.get("role") == "assistant" and isinstance(m.get("usage"), dict):
            u = m["usage"]
            s["calls"] += 1
            for k in ("input", "output", "cacheRead", "cacheWrite"):
                s[k] += int(u.get(k) or 0)
        if r.get("type") == "operation_finished" and r.get("outcome") == "failed":
            s["fail_total"] += 1
            msg = ((r.get("error") or {}).get("message") or "")
            if TRANSPORT_RE.search(msg):
                s["fail_transport"] += 1
    s["total"] = s["input"] + s["cacheRead"] + s["cacheWrite"] + s["output"]
    return s, playbooks


def parse_trace(path):
    nodes, tools = {}, []
    if not os.path.exists(path):
        return nodes, tools
    for line in open(path, encoding="utf-8", errors="replace"):
        try:
            r = json.loads(line)
        except Exception:
            continue
        ev = r.get("event") or r.get("type")
        if ev == "node_start":
            nodes.setdefault(r.get("node_id"), {})["start"] = r
        elif ev == "node_end":
            nodes.setdefault(r.get("node_id"), {}).update(r)
        elif ev == "tool_call":
            tools.append(r)
    return nodes, tools


def peak_concurrency(intervals):
    """intervals: [(start_ms, end_ms)] -> (peak, mean, span_ms)."""
    if not intervals:
        return 0, 0.0, 0
    events = []
    for a, b in intervals:
        if b < a:
            continue
        events.append((a, 1))
        events.append((b, -1))
    events.sort(key=lambda x: (x[0], x[1]))
    cur = peak = 0
    for _t, d in events:
        cur += d
        peak = max(peak, cur)
    t0 = min(a for a, _ in intervals)
    t1 = max(b for _, b in intervals)
    span = max(1, t1 - t0)
    busy = sum(max(0, b - a) for a, b in intervals)
    return peak, busy / span, span


def load_snapshots(path):
    rows = []
    if not os.path.exists(path):
        return rows
    for line in open(path, encoding="utf-8", errors="replace"):
        try:
            r = json.loads(line)
        except Exception:
            continue
        if "error" not in r and r.get("ts"):
            rows.append(r)
    return rows


def fmt_tok(v):
    if v >= 1e8:
        return f"{v / 1e8:.2f}亿"
    if v >= 1e6:
        return f"{v / 1e6:.2f}M"
    if v >= 1e3:
        return f"{v / 1e3:.1f}K"
    return str(int(v))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("root")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--raw", type=float, default=None, help="final raw score, for efficiency")
    ap.add_argument("--score", type=float, default=None, help="final composite score")
    ap.add_argument("--min-tok-per-hour", type=float, default=57.0, help="M tokens/h target")
    ap.add_argument("--min-efficiency", type=float, default=0.55, help="raw points per 10k tokens")
    ap.add_argument("--max-long-tool-share", type=float, default=0.30)
    ap.add_argument("--min-parallel", type=int, default=4)
    ap.add_argument("--max-parallel", type=int, default=6)
    args = ap.parse_args()

    root = os.path.abspath(args.root)
    ws = os.path.join(root, "workspace")
    main_sessions = find_jsonl(os.path.join(root, "sessions"))
    trace_dir = os.path.join(ws, ".rpi", "orchestrator-trace")
    trace_path = os.path.join(trace_dir, "orchestrator-trace.jsonl")
    child_sessions = find_jsonl(os.path.join(trace_dir, "sessions"))
    if not os.path.isdir(os.path.join(root, "sessions")) and os.path.isdir(trace_dir):
        # Root may itself be the workspace.
        ws = root
        trace_path = os.path.join(root, ".rpi", "orchestrator-trace", "orchestrator-trace.jsonl")
        child_sessions = find_jsonl(os.path.join(root, ".rpi", "orchestrator-trace", "sessions"))

    sessions = []
    playbooks = Counter()
    for p in main_sessions + child_sessions:
        s, pb = parse_session(p)
        sessions.append(s)
        playbooks.update(pb)
    tot = {k: sum(s[k] for s in sessions) for k in
           ("calls", "input", "output", "cacheRead", "cacheWrite", "total",
            "fail_total", "fail_transport")}
    spans = [s for s in sessions if s["first"] and s["last"]]
    first = min((s["first"] for s in spans), default=None)
    last = max((s["last"] for s in spans), default=None)
    wall_s = ((last - first) / 1000.0) if first and last else 0
    hours = wall_s / 3600.0 if wall_s else 0

    nodes, tools = parse_trace(trace_path)
    node_intervals = []
    for n in nodes.values():
        st = n.get("start") or {}
        if st.get("ts_ms") and n.get("ts_ms"):
            node_intervals.append((st["ts_ms"], n["ts_ms"]))
    node_peak, node_mean, _ = peak_concurrency(node_intervals)

    tool_intervals = []
    dur = []
    sched = {"dispatch", "plan", "goal"}
    for t in tools:
        if t.get("tool_name") in sched:
            continue
        d = t.get("duration_ms")
        if d is None and t.get("start_ms") and t.get("end_ms"):
            d = t["end_ms"] - t["start_ms"]
        if d is not None:
            dur.append(d)
            tool_intervals.append((t.get("start_ms") or 0, t.get("end_ms") or 0))
    long_intervals = [
        (t.get("start_ms") or 0, t.get("end_ms") or 0) for t in tools
        if t.get("tool_name") not in sched
        and ((t.get("duration_ms") if t.get("duration_ms") is not None
              else (t.get("end_ms") or 0) - (t.get("start_ms") or 0)) or 0) >= 30000
    ]
    long_peak, _long_mean, _ = peak_concurrency(long_intervals)
    long_share = (sum(d for d in dur if d >= 30000) / sum(dur)) if dur else 0.0

    # Workspace artifacts.
    result_files = rejected_files = rejected_lines = 0
    if os.path.isdir(ws):
        for dirpath, _dirs, files in os.walk(ws):
            if os.path.basename(dirpath) == ".git":
                continue
            for f in files:
                if f == "RESULT.md":
                    result_files += 1
                elif f == "rejected.jsonl":
                    rejected_files += 1
                    try:
                        with open(os.path.join(dirpath, f), encoding="utf-8", errors="replace") as fh:
                            rejected_lines += sum(1 for ln in fh if ln.strip())
                    except OSError:
                        pass

    snaps = load_snapshots(os.path.join(ws, ".bench", "snapshots.jsonl"))
    snap_first, snap_last = (snaps[0], snaps[-1]) if snaps else (None, None)
    snap_hours = ((snap_last["ts"] - snap_first["ts"]) / 3600.0) if snaps and len(snaps) > 1 else 0
    flags_gained = (snap_last["correct"] - snap_first["correct"]) if snaps else 0
    max_containers = max((len(s.get("containers") or []) for s in snaps), default=0)

    tok_per_h = (tot["total"] / hours / 1e6) if hours else 0.0
    eff = (args.raw / (tot["total"] / 1e4)) if args.raw and tot["total"] else None
    checks = []

    def check(name, ok, detail):
        checks.append({"name": name, "ok": bool(ok), "detail": detail})

    check("tokens/hour", tok_per_h >= args.min_tok_per_hour,
          f"{tok_per_h:.1f}M (target >= {args.min_tok_per_hour}M)")
    if eff is not None:
        check("efficiency", eff >= args.min_efficiency,
              f"{eff:.3f} raw/1e4 tok (target >= {args.min_efficiency})")
    check("long tool share", long_share <= args.max_long_tool_share,
          f"{100 * long_share:.0f}% (target <= {100 * args.max_long_tool_share:.0f}%)")
    check("peak node concurrency", args.min_parallel <= node_peak <= args.max_parallel,
          f"peak {node_peak}, mean {node_mean:.1f} (target {args.min_parallel}-{args.max_parallel})")
    check("transport failures", tot["fail_transport"] <= 5,
          f"{tot['fail_transport']} of {tot['fail_total']} failed operations")

    if args.json:
        print(json.dumps({
            "root": root, "hours": hours, "totals": tot, "tok_per_h_M": tok_per_h,
            "efficiency": eff, "node_peak": node_peak, "node_mean": node_mean,
            "tool_calls": len(tools), "tool_long_share": long_share, "long_tool_peak": long_peak,
            "nodes": len(nodes), "result_files": result_files,
            "rejected_files": rejected_files, "rejected_lines": rejected_lines,
            "playbooks": dict(playbooks), "snapshots": len(snaps),
            "flags_gained": flags_gained, "max_containers": max_containers, "checks": checks,
        }, ensure_ascii=False, indent=2))
        return 0

    print(f"== Zerg run report: {root} ==")
    print(f"会话文件: 主 {len(main_sessions)} + 子 {len(child_sessions)} | 墙钟跨度: {hours:.2f}h")
    print(f"模型调用 {tot['calls']} 次 | 总 token {fmt_tok(tot['total'])} "
          f"(cacheRead {100 * tot['cacheRead'] / (tot['total'] or 1):.1f}%, "
          f"output {100 * tot['output'] / (tot['total'] or 1):.2f}% = {fmt_tok(tot['output'])})")
    print(f"吞吐 {tok_per_h:.1f}M tok/h | output {tot['output'] / hours / 1e6 if hours else 0:.2f}M/h | "
          f"调用 {tot['calls'] / hours if hours else 0:.0f}/h")
    if eff is not None:
        print(f"单位效率: {eff:.3f} raw/万token (score {args.score})")
    print(f"传输失败 {tot['fail_transport']} / 失败操作 {tot['fail_total']}")
    if nodes:
        outcomes = Counter(n.get("outcome") or n.get("reason_kind") or "?" for n in nodes.values())
        print(f"节点 {len(nodes)} 个 {dict(outcomes)} | 并发 peak {node_peak} mean {node_mean:.1f}")
    if tools:
        durs = sorted(dur)
        p50 = durs[len(durs) // 2] if durs else 0
        print(f"工具 {len(tools)} 次 | p50 {p50}ms | ≥30s {100 * long_share:.0f}% | "
              f"长工具并发峰值 {long_peak}")
    print(f"产物: RESULT.md {result_files} 个 | rejected.jsonl {rejected_files} 个/{rejected_lines} 行 | "
          f"playbook 读取命中行 {sum(playbooks.values())} ({dict(list(playbooks.items())[:4])})")
    if snaps:
        print(f"快照 {len(snaps)} 条: flags {snap_first['correct']}→{snap_last['correct']} "
              f"(+{flags_gained}) | {flags_gained / snap_hours if snap_hours else 0:.1f} flags/h | "
              f"在线容器峰值 {max_containers}")
    else:
        print("快照: 无 (bench_snapshot.py 未运行或未采集)")
    print("-- 判定 --")
    for c in checks:
        print(f"  [{'PASS' if c['ok'] else 'WARN'}] {c['name']}: {c['detail']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
