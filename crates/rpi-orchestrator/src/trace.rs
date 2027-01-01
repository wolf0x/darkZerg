//! Opt-in, read-only observability sidecar for orchestrator subagents.
//!
//! Off by default: when `RPI_ORCHESTRATOR_TRACE` is unset, no files are read or
//! written beyond the existing orchestrator state, and child commands are byte
//! for byte identical to production.
//!
//! When enabled (`RPI_ORCHESTRATOR_TRACE=1`), each delegated child is given an
//! isolated `--session-dir` and `--session-id` so this module can tail the
//! child's rpi JSONL session **read-only** and pair `tool_started` with
//! `tool_result` into `tool_call` events (start/end/duration/ok). It also polls
//! the node's `notesFile` metadata and appended bytes to measure real write
//! timestamps and gaps — the data needed to judge heartbeat/staleness ideas
//! without guessing.
//!
//! No task text, tool arguments values, notes contents, prompts or model
//! outputs are ever copied into the trace. Only tool names, argument key names,
//! byte lengths, timestamps, counts and outcome codes are recorded.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const TRACE_ENV: &str = "RPI_ORCHESTRATOR_TRACE";
pub(crate) const TRACE_DIR_ENV: &str = "RPI_ORCHESTRATOR_TRACE_DIR";
const TRACE_FILE: &str = "orchestrator-trace.jsonl";
const SESSION_SUBDIR: &str = "sessions";
const EVENT_VERSION: u32 = 1;

/// Poll cadence for notes/session changes. The wait loop itself ticks at
/// `POLL_SLICE` (100ms); sampling at 500ms keeps stat/read overhead negligible
/// while still resolving second-level write gaps.
const SAMPLE_INTERVAL_MS: u64 = 500;
const MAX_SESSION_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_NOTES_READ_BYTES: usize = 256 * 1024;
const SESSION_SCAN_DEPTH: usize = 3;
const MAX_ARG_KEYS: usize = 8;
const MAX_NODE_ID_BYTES: usize = 64;

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn env_flag_enabled(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn safe_node_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            if out.len() >= MAX_NODE_ID_BYTES {
                break;
            }
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "node".to_string()
    } else {
        out
    }
}

struct TraceInner {
    dir: PathBuf,
    file: Mutex<File>,
    pid: u32,
}

#[derive(Clone)]
pub(crate) struct Trace {
    inner: Arc<TraceInner>,
}

impl Trace {
    /// Resolve from env; returns `None` unless tracing is explicitly enabled.
    pub(crate) fn from_env(cwd: Option<&Path>) -> Option<Self> {
        Self::resolve(cwd, |key| std::env::var(key).ok())
    }

    fn resolve(cwd: Option<&Path>, get_env: impl Fn(&str) -> Option<String>) -> Option<Self> {
        if !get_env(TRACE_ENV).as_deref().is_some_and(env_flag_enabled) {
            return None;
        }
        let base = get_env(TRACE_DIR_ENV)
            .filter(|dir| !dir.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let root = cwd.map(Path::to_path_buf).unwrap_or_else(|| {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                });
                root.join(".rpi").join("orchestrator-trace")
            });
        std::fs::create_dir_all(base.join(SESSION_SUBDIR)).ok()?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(base.join(TRACE_FILE))
            .ok()?;
        Some(Self {
            inner: Arc::new(TraceInner {
                dir: base,
                file: Mutex::new(file),
                pid: std::process::id(),
            }),
        })
    }

    pub(crate) fn session_dir(&self) -> PathBuf {
        self.inner.dir.join(SESSION_SUBDIR)
    }

    fn emit_value(&self, value: Value) {
        let Ok(mut file) = self.inner.file.lock() else {
            return;
        };
        if let Ok(line) = serde_json::to_string(&value) {
            if writeln!(file, "{line}").is_ok() {
                let _ = file.flush();
            }
        }
    }

    fn emit(&self, event: &str, mut fields: Map<String, Value>) {
        fields.insert("ts_ms".into(), json!(now_ms()));
        fields.insert("pid".into(), json!(self.inner.pid));
        fields.insert("v".into(), json!(EVENT_VERSION));
        fields.insert("event".into(), json!(event));
        self.emit_value(Value::Object(fields));
    }

    fn context(
        &self,
        node_id: &str,
        kind: &'static str,
        notes_path: Option<&Path>,
    ) -> TraceContext {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let session_id = format!("zerg-{}-{}-{nanos}", self.inner.pid, safe_node_id(node_id));
        TraceContext {
            node_id: safe_node_id(node_id),
            kind,
            notes_path: notes_path.map(Path::to_path_buf),
            session_id,
        }
    }
}

#[derive(Clone)]
pub(crate) struct TraceContext {
    node_id: String,
    kind: &'static str,
    notes_path: Option<PathBuf>,
    session_id: String,
}

impl TraceContext {
    pub(crate) fn new(
        trace: &Trace,
        node_id: &str,
        kind: &'static str,
        notes_path: Option<&Path>,
    ) -> Self {
        trace.context(node_id, kind, notes_path)
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }
}

#[derive(Default)]
struct NodeStats {
    tool_calls_total: u64,
    tool_calls_ok: u64,
    tool_calls_err: u64,
    assistant_turns: u64,
    notes_writes: u64,
    notes_max_gap_ms: u64,
    notes_lines: u64,
    session_lines_read: u64,
    session_found: bool,
}

pub(crate) struct NodeTrace {
    trace: Trace,
    ctx: TraceContext,
    start_ms: u64,
    last_sample_ms: u64,
    tailer: SessionTailer,
    notes: Option<NotesSampler>,
    stats: NodeStats,
}

impl NodeTrace {
    pub(crate) fn start(
        trace: &Trace,
        ctx: &TraceContext,
        max_turns: u64,
        timeout_secs: u64,
    ) -> Self {
        let start_ms = now_ms();
        let notes = ctx
            .notes_path
            .clone()
            .map(|path| NotesSampler::new(path, start_ms));
        let tailer = SessionTailer::new(trace.session_dir(), &ctx.session_id, start_ms);
        let mut fields = Map::new();
        fields.insert("node_id".into(), json!(ctx.node_id));
        fields.insert("kind".into(), json!(ctx.kind));
        fields.insert("max_turns".into(), json!(max_turns));
        fields.insert("timeout_secs".into(), json!(timeout_secs));
        fields.insert("session_id".into(), json!(ctx.session_id));
        fields.insert(
            "notes_name".into(),
            json!(ctx
                .notes_path
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())),
        );
        trace.emit("node_start", fields);
        Self {
            trace: trace.clone(),
            ctx: ctx.clone(),
            start_ms,
            last_sample_ms: start_ms,
            tailer,
            notes,
            stats: NodeStats::default(),
        }
    }

    /// Read-only poll of the notes file and the child's session JSONL.
    pub(crate) fn sample(&mut self) {
        let now = now_ms();
        if now.saturating_sub(self.last_sample_ms) < SAMPLE_INTERVAL_MS {
            return;
        }
        self.last_sample_ms = now;

        if let Some(notes) = self.notes.as_mut() {
            for event in notes.sample(now) {
                self.stats.notes_writes += 1;
                self.stats.notes_lines = event["total_lines"].as_u64().unwrap_or(0);
                let gap = event["gap_ms"].as_u64().unwrap_or(0);
                self.stats.notes_max_gap_ms = self.stats.notes_max_gap_ms.max(gap);
                let mut fields = event;
                fields.insert("node_id".into(), json!(self.ctx.node_id));
                self.trace.emit_value(Value::Object(fields));
            }
        }

        let mut events = Vec::new();
        self.tailer.poll(&mut events);
        self.stats.session_lines_read += self.tailer.lines_read_delta();
        self.stats.session_found = self.tailer.found();
        for mut event in events {
            match event.get("event").and_then(Value::as_str) {
                Some("tool_call") => {
                    self.stats.tool_calls_total += 1;
                    if event.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                        self.stats.tool_calls_ok += 1;
                    } else {
                        self.stats.tool_calls_err += 1;
                    }
                }
                Some("assistant_turn") => self.stats.assistant_turns += 1,
                _ => {}
            }
            event.insert("node_id".into(), json!(self.ctx.node_id));
            self.trace.emit_value(Value::Object(event));
        }
    }

    pub(crate) fn finish(self, outcome: &str, reason_kind: &str, output_bytes: usize) {
        let mut me = self;
        me.last_sample_ms = 0; // force one final read of whatever was flushed on exit
        me.sample();
        let unresolved = me.tailer.unresolved_starts();
        let mut fields = Map::new();
        fields.insert("node_id".into(), json!(me.ctx.node_id));
        fields.insert("kind".into(), json!(me.ctx.kind));
        fields.insert("outcome".into(), json!(outcome));
        fields.insert("reason_kind".into(), json!(reason_kind));
        fields.insert(
            "elapsed_ms".into(),
            json!(now_ms().saturating_sub(me.start_ms)),
        );
        fields.insert("output_bytes".into(), json!(output_bytes));
        fields.insert("tool_calls_total".into(), json!(me.stats.tool_calls_total));
        fields.insert("tool_calls_ok".into(), json!(me.stats.tool_calls_ok));
        fields.insert("tool_calls_err".into(), json!(me.stats.tool_calls_err));
        fields.insert("unresolved_starts".into(), json!(unresolved));
        fields.insert("assistant_turns".into(), json!(me.stats.assistant_turns));
        fields.insert("notes_writes".into(), json!(me.stats.notes_writes));
        fields.insert("notes_max_gap_ms".into(), json!(me.stats.notes_max_gap_ms));
        fields.insert("notes_lines".into(), json!(me.stats.notes_lines));
        fields.insert("session_found".into(), json!(me.stats.session_found));
        fields.insert(
            "session_lines_read".into(),
            json!(me.stats.session_lines_read),
        );
        me.trace.emit("node_end", fields);
    }
}

/// Emit a node's verification outcome without modifying graph state.
pub(crate) fn emit_verify(trace: Option<&Trace>, node_id: &str, ok: bool, reason: Option<&str>) {
    let Some(trace) = trace else {
        return;
    };
    let mut fields = Map::new();
    fields.insert("node_id".into(), json!(safe_node_id(node_id)));
    fields.insert("ok".into(), json!(ok));
    fields.insert("reason_kind".into(), json!(verify_reason_kind(reason)));
    trace.emit("node_verified", fields);
}

fn verify_reason_kind(reason: Option<&str>) -> &'static str {
    let Some(reason) = reason else {
        return "ok";
    };
    if reason.contains("expected file was not produced") {
        "missing_expected_file"
    } else if reason.contains("verification command failed") {
        "verify_command_failed"
    } else if reason.contains("timed out") {
        "verify_timeout"
    } else if reason.contains("cancelled") {
        "verify_cancelled"
    } else {
        "verify_error"
    }
}

struct NotesSampler {
    path: PathBuf,
    last_len: u64,
    last_lines: u64,
    last_write_ms: Option<u64>,
    start_ms: u64,
}

impl NotesSampler {
    fn new(path: PathBuf, start_ms: u64) -> Self {
        // Existing notes from an earlier attempt are continuation context, not
        // writes made by this node.
        let initial = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let last_lines = File::open(&path)
            .map(|file| {
                let mut buf = Vec::new();
                let _ = file.take(MAX_NOTES_READ_BYTES as u64).read_to_end(&mut buf);
                buf.iter().filter(|&&b| b == b'\n').count() as u64
            })
            .unwrap_or(0);
        Self {
            path,
            last_len: initial,
            last_lines,
            last_write_ms: None,
            start_ms,
        }
    }

    fn sample(&mut self, now: u64) -> Vec<Map<String, Value>> {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return Vec::new();
        };
        let len = meta.len();
        if len == self.last_len {
            return Vec::new();
        }
        let from = if len < self.last_len {
            0
        } else {
            self.last_len
        };
        let Ok(mut file) = File::open(&self.path) else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(from)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::new();
        let _ = file.take(MAX_NOTES_READ_BYTES as u64).read_to_end(&mut buf);
        let new_lines = buf.iter().filter(|&&b| b == b'\n').count() as u64;
        let bytes_delta = len.saturating_sub(from);
        let total_lines = if from == 0 {
            new_lines
        } else {
            self.last_lines.saturating_add(new_lines)
        };
        let mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64);
        let prev = self.last_write_ms.unwrap_or(self.start_ms);
        let ts_ms = mtime_ms.filter(|t| *t >= prev).unwrap_or(now.max(prev));
        let gap_ms = ts_ms.saturating_sub(prev);

        self.last_len = len;
        self.last_lines = total_lines;
        self.last_write_ms = Some(ts_ms);

        let mut fields = Map::new();
        fields.insert("ts_ms".into(), json!(ts_ms));
        fields.insert("event".into(), json!("notes_write"));
        fields.insert("bytes_delta".into(), json!(bytes_delta));
        fields.insert("lines_delta".into(), json!(new_lines));
        fields.insert("gap_ms".into(), json!(gap_ms));
        fields.insert("total_bytes".into(), json!(len));
        fields.insert("total_lines".into(), json!(total_lines));
        vec![fields]
    }
}

struct SessionTailer {
    dir: PathBuf,
    session_id: String,
    path: Option<PathBuf>,
    offset: u64,
    partial: String,
    lines_read_delta: u64,
    pending: HashMap<String, (u64, String, Vec<String>)>,
}

impl SessionTailer {
    fn new(dir: PathBuf, session_id: &str, _start_ms: u64) -> Self {
        Self {
            dir,
            session_id: session_id.to_string(),
            path: None,
            offset: 0,
            partial: String::new(),
            lines_read_delta: 0,
            pending: HashMap::new(),
        }
    }

    fn found(&self) -> bool {
        self.path.is_some()
    }

    fn lines_read_delta(&mut self) -> u64 {
        std::mem::take(&mut self.lines_read_delta)
    }

    fn unresolved_starts(&self) -> u64 {
        self.pending.len() as u64
    }

    fn discover(&mut self) {
        if self.path.is_some() {
            return;
        }
        let suffix = format!("_{}.jsonl", self.session_id);
        let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
        scan_dir(&self.dir, 0, &suffix, &mut best);
        if let Some((_, path)) = best {
            self.path = Some(path);
        }
    }

    fn poll(&mut self, out: &mut Vec<Map<String, Value>>) {
        self.lines_read_delta = 0;
        self.discover();
        let Some(path) = self.path.clone() else {
            return;
        };
        let Ok(mut file) = File::open(&path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut chunk = Vec::new();
        let Ok(read) = file.take(MAX_SESSION_READ_BYTES).read_to_end(&mut chunk) else {
            return;
        };
        if read == 0 {
            return;
        }
        self.offset += read as u64;
        self.partial.push_str(&String::from_utf8_lossy(&chunk));

        let mut complete = String::new();
        let mut lines = self.partial.split('\n').peekable();
        while let Some(line) = lines.next() {
            if lines.peek().is_none() {
                self.partial = line.to_string();
                break;
            }
            complete.push_str(line);
            complete.push('\n');
            self.lines_read_delta += 1;
        }
        for line in complete.lines() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            self.handle_record(&value, out);
        }
    }

    fn handle_record(&mut self, value: &Value, out: &mut Vec<Map<String, Value>>) {
        let kind = value.get("kind").and_then(Value::as_str);
        let typ = value.get("type").and_then(Value::as_str);
        let ts = value
            .get("timestamp")
            .and_then(Value::as_u64)
            .unwrap_or(now_ms());

        if kind == Some("record") && typ == Some("tool_started") {
            let call_id = value
                .get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if call_id.is_empty() {
                return;
            }
            let tool_name = value
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let arg_keys = value
                .get("effectiveArgs")
                .and_then(Value::as_object)
                .map(|obj| {
                    let mut keys: Vec<String> = obj.keys().cloned().collect();
                    keys.sort();
                    keys.truncate(MAX_ARG_KEYS);
                    keys
                })
                .unwrap_or_default();
            self.pending.insert(call_id, (ts, tool_name, arg_keys));
            return;
        }

        if kind == Some("entry") && typ == Some("message") {
            let Some(msg) = value.get("message").and_then(Value::as_object) else {
                return;
            };
            match msg.get("kind").and_then(Value::as_str) {
                Some("tool_result") => {
                    let call_id = msg
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let (start_ms, tool_name, arg_keys) = self.pending.remove(call_id).unwrap_or((
                        ts,
                        "unknown".to_string(),
                        Vec::new(),
                    ));
                    let end_ms = msg.get("timestamp").and_then(Value::as_u64).unwrap_or(ts);
                    let ok = !msg.get("isError").and_then(Value::as_bool).unwrap_or(false);
                    let mut fields = Map::new();
                    fields.insert("ts_ms".into(), json!(end_ms));
                    fields.insert("event".into(), json!("tool_call"));
                    fields.insert("tool_name".into(), json!(tool_name));
                    fields.insert("tool_call_id".into(), json!(call_id));
                    fields.insert("start_ms".into(), json!(start_ms));
                    fields.insert("end_ms".into(), json!(end_ms));
                    fields.insert("duration_ms".into(), json!(end_ms.saturating_sub(start_ms)));
                    fields.insert("ok".into(), json!(ok));
                    fields.insert("arg_keys".into(), json!(arg_keys));
                    out.push(fields);
                }
                Some("assistant") => {
                    let mut fields = Map::new();
                    fields.insert("ts_ms".into(), json!(ts));
                    fields.insert("event".into(), json!("assistant_turn"));
                    fields.insert(
                        "content_bytes".into(),
                        json!(msg
                            .get("content")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                                    .map(str::len)
                                    .sum::<usize>()
                            })
                            .unwrap_or(0)),
                    );
                    out.push(fields);
                }
                _ => {}
            }
        }
    }
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    suffix: &str,
    best: &mut Option<(std::time::SystemTime, PathBuf)>,
) {
    if depth > SESSION_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            scan_dir(&path, depth + 1, suffix, best);
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(suffix) || name.contains(".progress.jsonl") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(prev, _)| modified > *prev) {
            *best = Some((modified, path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zerg-trace-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_map(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key: &str| owned.get(key).cloned()
    }

    #[test]
    fn tracing_is_off_by_default_and_env_opt_in() {
        let off = Trace::resolve(None, env_map(&[]));
        assert!(off.is_none());
        let off = Trace::resolve(None, env_map(&[(TRACE_ENV, "0")]));
        assert!(off.is_none());

        let dir = temp_dir("resolve");
        let on = Trace::resolve(
            None,
            env_map(&[
                (TRACE_ENV, "1"),
                (TRACE_DIR_ENV, dir.to_string_lossy().as_ref()),
            ]),
        )
        .unwrap();
        assert_eq!(on.session_dir(), dir.join(SESSION_SUBDIR));
        assert!(on.session_dir().exists());
        assert!(dir.join(TRACE_FILE).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn events_are_single_line_json_and_append_only() {
        let dir = temp_dir("emit");
        let trace = Trace::resolve(
            None,
            env_map(&[
                (TRACE_ENV, "1"),
                (TRACE_DIR_ENV, dir.to_string_lossy().as_ref()),
            ]),
        )
        .unwrap();
        let mut fields = Map::new();
        fields.insert("node_id".into(), json!("n1"));
        trace.emit("node_start", fields.clone());
        trace.emit("node_end", fields);
        let text = std::fs::read_to_string(dir.join(TRACE_FILE)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            let value: Value = serde_json::from_str(line).unwrap();
            assert_eq!(value["v"], EVENT_VERSION);
            assert_eq!(value["node_id"], "n1");
            assert!(value["ts_ms"].is_u64());
            assert!(value["pid"].is_u64());
        }
        assert_eq!(
            serde_json::from_str::<Value>(lines[0]).unwrap()["event"],
            "node_start"
        );
        assert_eq!(
            serde_json::from_str::<Value>(lines[1]).unwrap()["event"],
            "node_end"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn session_tailer_pairs_tool_calls_without_leaking_arguments() {
        let dir = temp_dir("tailer");
        let session_id = "zerg-123-test";
        let session_dir = dir.join(SESSION_SUBDIR).join("--data-workspace--");
        std::fs::create_dir_all(&session_dir).unwrap();
        let session_file = session_dir.join(format!("2027-01-01T00-00-00-000Z_{session_id}.jsonl"));
        let lines = vec![
            json!({"kind":"header","version":4,"id":session_id,"cwd":"/data/workspace"}),
            json!({"kind":"record","type":"tool_started","timestamp":1000,"toolCallId":"c1","toolName":"bash","effectiveArgs":{"command":"curl -H 'TOKEN=secret' http://x","timeout":30}}),
            json!({"kind":"entry","type":"message","timestamp":1500,"message":{"kind":"tool_result","toolCallId":"c1","toolName":"bash","isError":false,"content":[{"type":"text","text":"flag{SECRET}"}]}}),
            json!({"kind":"record","type":"tool_started","timestamp":1600,"toolCallId":"c2","toolName":"read","effectiveArgs":{"path":"/data/secret"}}),
            json!({"kind":"entry","type":"message","timestamp":1700,"message":{"kind":"tool_result","toolCallId":"c2","toolName":"read","isError":true,"content":[{"type":"text","text":"denied"}]}}),
            json!({"kind":"entry","type":"message","timestamp":1800,"message":{"kind":"assistant","content":[{"type":"text","text":"thinking"}]}}),
        ];
        let text: String = lines
            .iter()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(&session_file, &text).unwrap();

        let mut tailer = SessionTailer::new(dir.join(SESSION_SUBDIR), session_id, 1000);
        let mut out = Vec::new();
        tailer.poll(&mut out);
        assert!(tailer.found());
        assert_eq!(tailer.unresolved_starts(), 0);
        assert_eq!(tailer.lines_read_delta(), 6);

        let calls: Vec<&Map<String, Value>> = out
            .iter()
            .filter(|e| e.get("event").and_then(Value::as_str) == Some("tool_call"))
            .collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["tool_name"], "bash");
        assert_eq!(calls[0]["duration_ms"], 500);
        assert_eq!(calls[0]["ok"], true);
        assert_eq!(calls[0]["arg_keys"], json!(["command", "timeout"]));
        assert_eq!(calls[1]["ok"], false);
        assert_eq!(calls[1]["duration_ms"], 100);
        assert_eq!(
            out.iter()
                .filter(|e| e["event"] == "assistant_turn")
                .count(),
            1
        );

        // No secrets in any emitted field.
        let dumped = serde_json::to_string(&out).unwrap();
        assert!(!dumped.contains("secret"));
        assert!(!dumped.contains("SECRET"));

        // Incremental polling must not duplicate events.
        let mut second = Vec::new();
        tailer.poll(&mut second);
        assert!(second.is_empty());
        assert_eq!(tailer.lines_read_delta(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn notes_sampler_records_write_timestamps_and_gaps() {
        let dir = temp_dir("notes");
        let notes = dir.join("NOTES.md");
        std::fs::write(&notes, "seed\n").unwrap();
        let mut sampler = NotesSampler::new(notes.clone(), 1000);
        assert!(
            sampler.sample(1100).is_empty(),
            "initial content is not a new write"
        );

        std::fs::OpenOptions::new()
            .append(true)
            .open(&notes)
            .unwrap()
            .write_all(b"step1\nstep2\n")
            .unwrap();
        let events = sampler.sample(1600);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "notes_write");
        assert_eq!(events[0]["lines_delta"], 2);
        assert_eq!(events[0]["total_lines"], 3);
        assert_eq!(events[0]["bytes_delta"], 12);
        assert!(events[0]["gap_ms"].as_u64().unwrap() >= 600);
        assert!(sampler.sample(1700).is_empty());

        std::fs::OpenOptions::new()
            .append(true)
            .open(&notes)
            .unwrap()
            .write_all(b"step3\n")
            .unwrap();
        let events = sampler.sample(2000);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["lines_delta"], 1);
        assert_eq!(events[0]["total_lines"], 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn verify_reason_kind_classifies_failures() {
        assert_eq!(verify_reason_kind(None), "ok");
        assert_eq!(
            verify_reason_kind(Some("expected file was not produced: FLAGS.txt")),
            "missing_expected_file"
        );
        assert_eq!(
            verify_reason_kind(Some("verification command failed: sh: exit 2")),
            "verify_command_failed"
        );
    }

    #[test]
    fn safe_node_id_strips_untrusted_characters() {
        assert_eq!(safe_node_id("easy/web-01.x"), "easy_web-01.x");
        assert_eq!(safe_node_id("../../../etc/passwd"), ".._.._.._etc_passwd");
        assert_eq!(safe_node_id(""), "node");
    }
}
