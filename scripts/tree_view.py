#!/usr/bin/env python3
"""Render the P6 arbiter rev tree and event log as a standalone local HTML view.

Usage:
  python3 scripts/tree_view.py [--exam-dir PATH] [--out PATH] [--watch SECONDS]

Reads <exam-dir>/workspace/.zerg/{world.json,events.jsonl} and
<exam-dir>/sessions/<sid>/**/*.jsonl for goal-state; writes a self-contained
HTML file. No third-party dependencies; all text is HTML-escaped.
"""
import argparse
import html
import json
import os
import time

DEFAULT_EXAM = os.path.join("G:/VSCode/Zerg", ".cache", "exam-20270102-p6")


def find_goals(exam_dir):
    out = {}
    base = os.path.join(exam_dir, "sessions")
    if not os.path.isdir(base):
        return out
    for sid in sorted(os.listdir(base)):
        last = None
        for dp, _, fns in os.walk(os.path.join(base, sid)):
            for fn in fns:
                if not fn.endswith(".jsonl") or ".progress" in fn:
                    continue
                try:
                    for line in open(os.path.join(dp, fn), encoding="utf-8", errors="replace"):
                        if '"goal-state"' not in line:
                            continue
                        rec = json.loads(line)
                        if rec.get("customType") == "goal-state" and isinstance(rec.get("data"), dict):
                            last = rec["data"].get("active")
                except (OSError, ValueError):
                    continue
        if isinstance(last, dict):
            out[sid] = last
    return out


def mask_ref(ref):
    s = str(ref or "")
    return s[:10] + "…" + s[-4:] if len(s) > 16 else s


def render(exam_dir, out_path):
    ws = os.path.join(exam_dir, "workspace")
    state_path = os.path.join(ws, ".zerg", "world.json")
    event_path = os.path.join(ws, ".zerg", "events.jsonl")
    with open(state_path, encoding="utf-8") as fh:
        state = json.load(fh)
    tree = state.get("tree") or state
    rev = tree.get("rev", 1)
    sessions = tree.get("sessions") or {}
    goals = tree.get("goals") or {}
    frontiers = tree.get("frontiers") or {}
    fruits = tree.get("fruits") or {}
    leases = state.get("leases") or {}
    goals_by_parent = {}
    for gid, g in goals.items():
        goals_by_parent.setdefault(g.get("parent"), []).append((gid, g))
    fruits_by_parent = {}
    for fid, f in fruits.items():
        fruits_by_parent.setdefault(f.get("parent"), []).append((fid, f))
    fronts_by_parent = {}
    for fid, f in frontiers.items():
        fronts_by_parent.setdefault(f.get("parent"), []).append((fid, f))
    goal_states = find_goals(exam_dir)

    sids = sorted(sessions) or ["s1", "s2", "s3"]
    col_w = 300
    pad = 36
    width = max(900, pad * 2 + col_w * len(sids))
    card_h = 62
    gap = 18
    top = 120
    y = top
    columns = []
    for sid in sids:
        cy = top
        items = []
        gstate = goal_states.get(sid) or {}
        items.append((cy, f"{sid} · goal {str(gstate.get('id', ''))[:8] or '—'}",
                      f"status={gstate.get('status', 'none')} · turns={gstate.get('turnsUsed', '-')}", "active"))
        cy += card_h + gap
        for gid, g in sorted(goals_by_parent.get(sid, []), key=lambda x: x[1].get("created_ms", 0)):
            status = g.get("status", "open")
            fl = "%s/%s flags" % (g.get("fruits", 0), g.get("total_flags", 1))
            fr = fronts_by_parent.get(gid, [])
            sub = "%s · %s · %s" % (gid, fl, ",".join(x[0] for x in fr) or "no frontier")
            items.append((cy, "%s · %s" % (g.get("task", "?"), status), sub,
                          "resolved" if status == "resolved" else "open"))
            cy += card_h + gap
            for fid, f in fruits_by_parent.get(gid, []):
                items.append((cy, "%s · fruit" % fid,
                              "judge-verified %s" % mask_ref(f.get("flag_ref")), "fruit"))
                cy += card_h + gap
        columns.append(items)
        y = max(y, cy)
    height = y + 36

    svg = ['<svg viewBox="0 0 %d %d" width="100%%" xmlns="http://www.w3.org/2000/svg">' % (width, height)]
    svg.append('<rect x="%d" y="24" width="%d" height="56" rx="10" class="root"/>' % (width // 2 - 150, 300))
    svg.append('<text x="%d" y="46" text-anchor="middle" class="t1">Controller · rev %s</text>' % (width // 2, rev))
    svg.append('<text x="%d" y="66" text-anchor="middle" class="t2">cap=%s · slots=%s · online≤%s · leases=%d · fruits=%d</text>' % (
        width // 2, state.get("cap", "-"), state.get("slots", "-"), state.get("max_online", "-"),
        len(leases), len(fruits)))
    for i, items in enumerate(columns):
        cx = pad + i * col_w
        mid = cx + (col_w - 24) / 2
        svg.append('<path d="M%d 80 L%d 96 L%d 96 L%d %d" class="edge"/>' % (
            width // 2, width // 2, mid, mid, items[0][0]))
        for cy, title, sub, kind in items:
            svg.append('<path d="M%d %d L%d %d" class="edge"/>' % (mid, cy - gap, mid, cy) if cy > top else "")
            svg.append('<rect x="%d" y="%d" width="%d" height="%d" rx="8" class="card %s"/>' % (
                cx, cy, col_w - 24, card_h, kind))
            svg.append('<text x="%d" y="%d" class="t1">%s</text>' % (
                cx + 14, cy + 25, html.escape(title)))
            svg.append('<text x="%d" y="%d" class="t2">%s</text>' % (
                cx + 14, cy + 46, html.escape(sub)))
    svg.append('</svg>')

    events = []
    if os.path.isfile(event_path):
        for line in open(event_path, encoding="utf-8", errors="replace"):
            try:
                events.append(json.loads(line))
            except ValueError:
                continue
    rows = []
    for e in reversed(events):
        t = time.strftime("%H:%M:%S", time.localtime(e.get("t", 0) / 1000)) if e.get("t") else "-"
        rows.append("<tr><td>%s</td><td>%s</td><td>%s</td><td>%s</td><td>%s</td><td>%s</td></tr>" % (
            html.escape(t), html.escape(str(e.get("type", ""))), html.escape(str(e.get("session", ""))),
            html.escape(str(e.get("task", ""))), html.escape(str(e.get("goal", ""))),
            html.escape(str(e.get("rev", "")))))
    doc = """<!doctype html><html lang="zh-CN"><meta charset="utf-8">
<title>P6 调度树 rev %s</title><style>
:root{color-scheme:light dark}body{font-family:system-ui,-apple-system,sans-serif;margin:24px;background:var(--background,#fff);color:var(--foreground,#111)}
h1{font-size:18px;font-weight:500}h2{font-size:15px;font-weight:500;margin-top:28px}
.root{fill:var(--secondary,#eef2f7);stroke:var(--border,#ccd);stroke-width:1}
.card{stroke-width:1}.active{fill:var(--secondary,#eef2f7);stroke:var(--border,#ccd)}
.open{fill:var(--secondary,#eef2f7);stroke:var(--border,#ccd)}
.resolved,.fruit{fill:var(--status-success-surface,#e7f6ec);stroke:var(--status-success,#2a8)}
.edge{fill:none;stroke:var(--border,#bcc);stroke-width:1}
.t1{font-size:13px;font-weight:500;fill:var(--foreground,#111)}
.t2{font-size:11px;fill:var(--muted-foreground,#666)}
table{border-collapse:collapse;font-size:12px;width:100%%}td,th{border-bottom:1px solid var(--border,#ddd);padding:5px 8px;text-align:left}
th{font-weight:500;color:var(--muted-foreground,#666)}code{font-family:ui-monospace,monospace}
</style><h1>P6 调度树 · rev %s</h1>
<p class="t2">生成于 %s · 数据源 <code>%s</code>（flag_ref 已掩码，原文见 world.json）</p>
%s<h2>事件回溯（%d 条，最新在前）</h2>
<table><thead><tr><th>时间</th><th>类型</th><th>session</th><th>task</th><th>goal</th><th>rev</th></tr></thead><tbody>%s</tbody></table>
</html>""" % (rev, rev, time.strftime("%Y-%m-%d %H:%M:%S"), html.escape(state_path),
              "".join(svg), len(events), "".join(rows))
    with open(out_path, "w", encoding="utf-8") as fh:
        fh.write(doc)
    return rev, len(goals), len(fruits), len(events)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exam-dir", default=DEFAULT_EXAM)
    ap.add_argument("--out", default=None)
    ap.add_argument("--watch", type=int, default=0)
    a = ap.parse_args()
    out = a.out or os.path.join(a.exam_dir, "tree.html")
    while True:
        rev, ng, nf, ne = render(a.exam_dir, out)
        print("rev=%d goals=%d fruits=%d events=%d -> %s" % (rev, ng, nf, ne, out))
        if a.watch <= 0:
            return 0
        time.sleep(a.watch)


if __name__ == "__main__":
    raise SystemExit(main())
