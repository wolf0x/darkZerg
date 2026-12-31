#!/usr/bin/env python3
"""Zerg 实时看板：轮询容器内 rpi 的会话 jsonl，提供 JSON API 与静态页面。

用法：
    python dashboard/server.py            # http://127.0.0.1:8900
环境变量 / 参数：
    --container  zerg-ctf                容器名
    --session-dir /data/sessions         rpi 会话根目录
    --port 8900                          监听端口（仅绑定 127.0.0.1）
    --interval 0.7                       轮询间隔（秒）

只依赖标准库与宿主机的 `docker` 命令；不会改写容器内任何文件。
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

MAX_RESULT = 16000  # 单条工具结果回传给前端的最大字符数
MAX_TEXT = 12000    # 单条文本/思考块最大字符数
HEAD = 11000        # 截断时保留头部
TAIL = 4000         # 截断时保留尾部

HERE = Path(__file__).resolve().parent


def clip(text: str, limit: int = MAX_RESULT) -> tuple[str, bool]:
    """截断超长文本，保留头尾，返回 (文本, 是否截断)。"""
    if text is None:
        return "", False
    text = str(text)
    if len(text) <= limit:
        return text, False
    head = min(HEAD, limit)
    tail = min(TAIL, limit - head)
    omitted = len(text) - head - tail
    return f"{text[:head]}\n\n… [已省略 {omitted} 字符] …\n\n{text[-tail:]}", True


def blocks_text(content) -> str:
    """把 message.content（字符串或块列表）拼成纯文本。"""
    if content is None:
        return ""
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for block in content:
            if isinstance(block, str):
                parts.append(block)
            elif isinstance(block, dict):
                if isinstance(block.get("text"), str):
                    parts.append(block["text"])
                elif block.get("type") == "image":
                    parts.append("[image]")
        return "\n".join(p for p in parts if p)
    return str(content)


def run_docker(container: str, script: str, timeout: int = 25) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["docker", "exec", container, "sh", "-c", script],
        capture_output=True,
        timeout=timeout,
    )


class Tracker:
    """增量读取会话文件并归并成前端可渲染的 item 流。"""

    def __init__(self, container: str, session_dir: str):
        self.container = container
        self.session_dir = session_dir
        self.lock = threading.Lock()
        self.file: str | None = None
        self.offset = 0
        self.partial = b""
        self.error: str | None = None
        self.activity: dict = {"files": [], "subagents": 0}
        self._polls = 0
        self._reset()

    # ---- 状态 -----------------------------------------------------------
    def _reset(self) -> None:
        self.items: list[dict] = []
        self.by_id: dict[str, dict] = {}
        self.tools: dict[str, dict] = {}
        self.rev = 0
        self.header: dict | None = None
        self.goal: dict | None = None
        self.stats: dict = {
            "startedAt": None,
            "lastTs": None,
            "lastAssistantTs": None,
            "lastToolName": None,
            "turns": 0,
            "toolCalls": 0,
            "toolsDone": 0,
            "toolErrors": 0,
            "tokens": {
                "input": 0, "output": 0, "reasoning": 0,
                "cacheRead": 0, "cacheWrite": 0, "total": 0,
            },
            "toolCounts": {},
        }

    def _touch(self, item: dict) -> None:
        self.rev += 1
        item["rev"] = self.rev

    # ---- 采集 -----------------------------------------------------------
    def poll(self) -> None:
        try:
            path = self._resolve()
        except Exception as exc:  # 容器未运行等
            self._set_error(f"无法定位会话文件: {exc}")
            return
        if not path:
            self._set_error(f"容器 {self.container} 中 {self.session_dir} 下没有会话文件")
            return
        if path != self.file:
            self.file = path
            self.offset = 0
            self.partial = b""
            self._reset()
        try:
            data = self._tail(path)
        except Exception as exc:
            self._set_error(f"读取会话失败: {exc}")
            return
        if not data:
            self.error = None
            return
        self.partial += data
        self.offset += len(data)
        consumed = 0
        rows = []
        while True:
            idx = self.partial.find(b"\n", consumed)
            if idx < 0:
                break
            line = self.partial[consumed:idx].strip()
            consumed = idx + 1
            if not line:
                continue
            try:
                rows.append(json.loads(line.decode("utf-8", "replace")))
            except Exception:
                continue
        self.partial = self.partial[consumed:]
        if rows:
            with self.lock:
                self.error = None
                for row in rows:
                    try:
                        self._apply(row)
                    except Exception:
                        continue
        self._polls += 1
        if self._polls % 4 == 1:
            self._collect_activity()

    def _collect_activity(self) -> None:
        """子代理进程数与工作区近期文件变动（dispatch 期间主会话日志不动，靠它体现活性）。"""
        script = (
            "echo @@SUB; pgrep -fc 'rpi -p --no-sessio[n]' 2>/dev/null || echo 0; "
            "echo @@FILES; "
            "find /data/workspace -maxdepth 3 -type f -mmin -45 -printf '%T@\\t%p\\n' "
            "2>/dev/null | sort -rn | head -8"
        )
        try:
            proc = run_docker(self.container, script)
            out = proc.stdout.decode("utf-8", "replace")
        except Exception:
            return
        subagents = 0
        files: list[dict] = []
        section = None
        for raw in out.splitlines():
            line = raw.strip()
            if line == "@@SUB":
                section = "sub"
                continue
            if line == "@@FILES":
                section = "files"
                continue
            if not line:
                continue
            if section == "sub":
                try:
                    subagents = max(subagents, int(line))
                except ValueError:
                    pass
            elif section == "files" and "\t" in line:
                mtime, path = line.split("\t", 1)
                try:
                    files.append({"ts": int(float(mtime) * 1000), "path": path})
                except ValueError:
                    continue
        with self.lock:
            self.activity = {"files": files, "subagents": subagents}

    def _set_error(self, message: str) -> None:
        with self.lock:
            self.error = message

    def _resolve(self) -> str | None:
        # rpi 同时维护 *.jsonl.progress.jsonl（侧写文件）；只取主会话文件。
        cmd = (
            f"ls -t {self.session_dir}/*/*.jsonl 2>/dev/null "
            r"| grep -v '\.progress\.jsonl$' | head -1"
        )
        proc = run_docker(self.container, cmd)
        out = proc.stdout.decode("utf-8", "replace").strip()
        return out.splitlines()[0] if out else None

    def _tail(self, path: str) -> bytes:
        proc = run_docker(self.container, f"tail -c +{self.offset + 1} {path}")
        if proc.returncode != 0:
            raise RuntimeError(proc.stderr.decode("utf-8", "replace").strip() or "tail failed")
        return proc.stdout

    # ---- 归并 -----------------------------------------------------------
    def _apply(self, row: dict) -> None:
        if row.get("kind") == "header" and not self.header:
            self.header = {
                "version": row.get("version"),
                "id": row.get("id"),
                "cwd": row.get("cwd"),
                "createdAt": row.get("createdAt"),
            }
            self._see_ts(row.get("createdAt"))
            return

        row_type = row.get("type")
        ts = row.get("timestamp")

        if row_type == "message":
            msg = row.get("message") or {}
            role = msg.get("role")
            eid = row.get("id")
            if role == "user":
                text, _ = clip(blocks_text(msg.get("content")), MAX_TEXT)
                item = {
                    "id": eid, "kind": "user", "ts": ts, "seq": row.get("seq"),
                    "text": text,
                }
                self._add(item)
                self._touch(item)
                self._see_ts(ts)
            elif role == "assistant":
                self._apply_assistant(row, msg, ts)
            elif role == "toolResult":
                self._apply_tool_result(msg, ts)
            return

        if row_type == "custom" and row.get("customType") == "goal-state":
            active = (row.get("data") or {}).get("active")
            if isinstance(active, dict):
                self.goal = {
                    "id": active.get("id"),
                    "title": active.get("title"),
                    "status": active.get("status"),
                    "iteration": active.get("iteration"),
                    "turnsUsed": active.get("turnsUsed"),
                    "maxTurns": active.get("maxTurns"),
                    "tokensUsed": active.get("tokensUsed"),
                    "tokenBudget": active.get("tokenBudget"),
                    "automaticTurns": active.get("automaticTurns"),
                    "noProgressCount": active.get("noProgressCount"),
                    "startedAt": active.get("startedAt"),
                    "updatedAt": active.get("updatedAt"),
                    "safetyPauseCause": active.get("safetyPauseCause"),
                    "terminatedBy": active.get("terminatedBy"),
                    "revision": (row.get("data") or {}).get("revision"),
                }
            return

        if row_type == "tool_started":
            # assistant message 已经在流里给出参数；这里只做兜底补全。
            cid = row.get("toolCallId")
            tool = self.tools.get(cid)
            if tool is not None and not tool.get("args") and row.get("effectiveArgs"):
                tool["args"] = row.get("effectiveArgs")
                owner = self.by_id.get(tool.get("owner"))
                if owner:
                    self._touch(owner)
            return

    def _apply_assistant(self, row: dict, msg: dict, ts) -> None:
        eid = row.get("id")
        if eid in self.by_id:
            return
        texts, thinking, tools = [], [], []
        for block in msg.get("content") or []:
            if not isinstance(block, dict):
                continue
            btype = block.get("type")
            if btype == "text":
                text, _ = clip(block.get("text") or "", MAX_TEXT)
                if text.strip():
                    texts.append(text)
            elif btype == "thinking":
                text, _ = clip(block.get("thinking") or block.get("text") or "", MAX_TEXT)
                if text.strip():
                    thinking.append(text)
            elif btype == "toolCall":
                cid = block.get("id") or f"{eid}-{len(tools)}"
                tool = {
                    "cid": cid,
                    "name": block.get("name") or "?",
                    "args": block.get("arguments"),
                    "ts": ts,
                    "status": "running",
                    "result": None,
                    "resultTs": None,
                    "durationMs": None,
                    "isError": False,
                    "owner": eid,
                }
                tools.append(tool)
                self.tools[cid] = tool
                counts = self.stats["toolCounts"]
                counts[tool["name"]] = counts.get(tool["name"], 0) + 1
        usage = msg.get("usage") or {}
        item = {
            "id": eid,
            "kind": "assistant",
            "ts": ts,
            "seq": row.get("seq"),
            "model": msg.get("model"),
            "provider": msg.get("provider"),
            "texts": texts,
            "thinking": thinking,
            "tools": tools,
            "usage": usage,
            "stopReason": msg.get("stopReason"),
        }
        self._add(item)
        self._touch(item)

        self.stats["turns"] += 1
        self.stats["toolCalls"] += len(tools)
        self.stats["lastAssistantTs"] = ts
        if msg.get("model"):
            self.stats["model"] = msg.get("model")
        tokens = self.stats["tokens"]
        for key in ("input", "output", "reasoning", "cacheRead", "cacheWrite"):
            val = usage.get(key)
            if isinstance(val, (int, float)):
                tokens[key] = tokens.get(key, 0) + val
        total = usage.get("totalTokens", usage.get("total"))
        if isinstance(total, (int, float)):
            tokens["total"] = tokens.get("total", 0) + total
        self._see_ts(ts)

    def _apply_tool_result(self, msg: dict, ts) -> None:
        cid = msg.get("toolCallId")
        text, truncated = clip(blocks_text(msg.get("content")), MAX_RESULT)
        tool = self.tools.get(cid)
        if tool is None:
            # 结果先于调用到达（不应发生）或属于更早的会话：作为独立项展示。
            item = {
                "id": f"orphan-{cid or ts}",
                "kind": "assistant",
                "ts": ts,
                "seq": None,
                "model": None,
                "texts": [],
                "thinking": [],
                "tools": [{
                    "cid": cid, "name": msg.get("toolName") or "?",
                    "args": None, "ts": ts,
                    "status": "error" if msg.get("isError") else "ok",
                    "result": text, "truncated": truncated,
                    "resultTs": ts, "durationMs": None,
                    "isError": bool(msg.get("isError")), "owner": None,
                }],
                "usage": {},
                "stopReason": None,
            }
            self._add(item)
            self._touch(item)
            return
        tool["result"] = text
        tool["truncated"] = truncated
        tool["resultTs"] = ts
        tool["isError"] = bool(msg.get("isError"))
        tool["status"] = "error" if tool["isError"] else "ok"
        if isinstance(tool.get("ts"), (int, float)) and isinstance(ts, (int, float)):
            tool["durationMs"] = max(0, int(ts - tool["ts"]))
        self.stats["toolsDone"] += 1
        if tool["isError"]:
            self.stats["toolErrors"] += 1
        self.stats["lastToolName"] = tool["name"]
        owner = self.by_id.get(tool.get("owner"))
        if owner is not None:
            self._touch(owner)
        self._see_ts(ts)

    def _add(self, item: dict) -> None:
        if item["id"] in self.by_id:
            return
        self.by_id[item["id"]] = item
        self.items.append(item)

    def _see_ts(self, ts) -> None:
        if not isinstance(ts, (int, float)):
            return
        if self.stats["startedAt"] is None or ts < self.stats["startedAt"]:
            self.stats["startedAt"] = ts
        if self.stats["lastTs"] is None or ts > self.stats["lastTs"]:
            self.stats["lastTs"] = ts

    # ---- 快照 -----------------------------------------------------------
    def snapshot(self, after: int = 0) -> dict:
        with self.lock:
            reset = after > self.rev
            items = [] if reset else [it for it in self.items if it.get("rev", 0) > after]
            return {
                "rev": self.rev,
                "reset": reset,
                "now": int(time.time() * 1000),
                "file": self.file,
                "error": self.error,
                "header": self.header,
                "goal": self.goal,
                "stats": self.stats,
                "activity": self.activity,
                "items": items,
            }


class Handler(BaseHTTPRequestHandler):
    tracker: Tracker = None  # type: ignore[assignment]
    server_version = "ZergDashboard/1.0"

    def log_message(self, fmt, *args):  # 静默访问日志，避免刷屏
        pass

    def _send(self, status: int, body: bytes, ctype: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        parsed = urlparse(self.path)
        path = parsed.path
        if path in ("/", "/index.html"):
            try:
                body = (HERE / "index.html").read_bytes()
            except OSError as exc:
                self._send(500, f"index.html missing: {exc}".encode(), "text/plain; charset=utf-8")
                return
            self._send(200, body, "text/html; charset=utf-8")
            return
        if path == "/api/state":
            qs = parse_qs(parsed.query)
            try:
                after = int((qs.get("after") or ["0"])[0])
            except ValueError:
                after = 0
            body = json.dumps(self.tracker.snapshot(after), ensure_ascii=False).encode("utf-8")
            self._send(200, body, "application/json; charset=utf-8")
            return
        if path == "/favicon.ico":
            self._send(204, b"", "image/x-icon")
            return
        self._send(404, b"not found", "text/plain; charset=utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Zerg live dashboard")
    parser.add_argument("--container", default=os.environ.get("ZERG_CONTAINER", "zerg-ctf"))
    parser.add_argument("--session-dir", default=os.environ.get("ZERG_SESSION_DIR", "/data/sessions"))
    parser.add_argument("--port", type=int, default=int(os.environ.get("ZERG_DASHBOARD_PORT", "8900")))
    parser.add_argument("--interval", type=float, default=0.7)
    args = parser.parse_args()

    tracker = Tracker(args.container, args.session_dir)
    Handler.tracker = tracker

    def loop() -> None:
        while True:
            try:
                tracker.poll()
            except Exception as exc:  # 保持线程存活
                tracker._set_error(f"轮询异常: {exc}")
            time.sleep(args.interval)

    threading.Thread(target=loop, daemon=True).start()

    httpd = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"[zerg-dashboard] http://127.0.0.1:{args.port}  (container={args.container}, dir={args.session_dir})", flush=True)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
