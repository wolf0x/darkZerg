//! The `dispatch` tool: run one wave of the DAG.
//!
//! Scheduling is deterministic code, not a model decision: the ready set is
//! "pending nodes whose dependencies are all done", and it is executed with at
//! most `maxParallel` concurrent child processes. One call advances **one wave**,
//! so the orchestrator sees the results and can reshape the graph before the
//! next call.

use crate::control::Control;
use crate::graph::{default_notes_file, Graph, Node, Status};
use crate::kit::{progress, result_with_details, Progress};
use crate::runtime::Registration;
use crate::spawn::{self, POLL_SLICE};
use crate::{lock_graph, lock_graph_for_wave};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const DEFAULT_MAX_PARALLEL: usize = 4;
const MAX_PARALLEL_CAP: usize = 16;
const RESULT_SUMMARY_BYTES: usize = 2_000;
/// How much of an existing notes file is prepended to a retried node's task.
const NOTES_PREPEND_BYTES: usize = 3_000;
/// How much of a failed node's notes file is returned to the parent.
const NOTES_FAILURE_BYTES: usize = 1_800;
/// Fallback verification budget when a node somehow has no timeout (never in
/// practice: `Node::from_value` clamps every node to at least
/// `MIN_TIMEOUT_SECS`).
const MIN_VERIFY_SECS: u64 = 10;

pub fn dispatch(
    registration: &Registration,
    params: &Value,
    control: &Control,
    progress_tx: &Progress,
) -> Result<String, String> {
    dispatch_with(registration, params, control, progress_tx, run_wave)
}

pub(super) fn dispatch_with(
    registration: &Registration,
    params: &Value,
    control: &Control,
    progress_tx: &Progress,
    run: impl FnOnce(
        &Graph,
        &[String],
        usize,
        &Control,
        &Progress,
        &crate::host::Selection,
        Option<&Path>,
    ) -> Vec<(String, Result<String, String>)>,
) -> Result<String, String> {
    control.check()?;
    let max_parallel = params
        .get("maxParallel")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_MAX_PARALLEL as u64)
        .clamp(1, MAX_PARALLEL_CAP as u64) as usize;

    let stall_limit = crate::stall::configured_limit();
    let mut guard = lock_graph(registration, params);
    if guard.is_running() {
        return Err("dispatch is already running: wait for the current wave to finish".into());
    }
    if guard.stall().stalled {
        let acknowledged = params
            .get("acknowledgeStall")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !acknowledged {
            return Err(format!(
                "stalled: {} consecutive wave(s) produced no new done nodes. \
                 Revise the graph (plan update), then call dispatch with acknowledgeStall=true, \
                 or replace the plan with plan(action=set).",
                guard.stall().streak
            ));
        }
        guard.stall_mut().acknowledge();
    }
    let generation = guard.generation();
    let graph = guard.graph_mut();
    if graph.nodes.is_empty() {
        return Err("no plan yet: call plan(action=set, nodes=[...]) first".into());
    }

    let ready = graph.ready();
    if ready.is_empty() {
        if graph.has_pending() {
            let blocked = graph.pending_ids().join(", ");
            return Err(format!(
                "no progress: no pending node is ready (blocked by unmet dependencies): {blocked}"
            ));
        }
        return Ok(result_with_details(
            &format!("nothing left to dispatch\n\n{}", graph.render()),
            graph.to_details(),
        ));
    }
    let done_before = graph.nodes.iter().filter(|node| node.is_done()).count();

    for id in &ready {
        if let Some(node) = graph.get_mut(id) {
            node.status = Status::Running;
            // Materialize the notes path now so the snapshot, the child task and
            // the failure readback all agree on one file even when the node
            // omitted `notesFile`.
            if node.notes_file.is_none() {
                node.notes_file = Some(default_notes_file(&node.id));
            }
        }
    }

    // Snapshot before releasing the lock into the wave: the children run for a
    // long time and must not hold the state lock (a blocked wave must not block
    // `plan`, and vice versa).
    let snapshot = graph.clone();
    drop(guard);
    // Nodes that name neither a provider nor a model run on this session's
    // binding, exactly like a standalone `subagent` call.
    let parent = crate::host::parent_selection(registration.host.as_ref(), params);
    let cwd = crate::host::tool_cwd(params);
    let outcomes = run(
        &snapshot,
        &ready,
        max_parallel,
        control,
        progress_tx,
        &parent,
        cwd,
    );

    // Reject an already stale wave before running acceptance commands, then
    // keep verification outside the graph lock so plan/show and session
    // switches remain responsive. Validate again before applying any results.
    drop(lock_graph_for_wave(registration, params, generation)?);
    let outcomes: Vec<_> = outcomes
        .into_iter()
        .map(|(id, outcome)| {
            let spec = snapshot.get(&id);
            let verified = match &outcome {
                Ok(_) => verify_node(
                    spec.and_then(|node| node.expect_file.as_deref()),
                    spec.and_then(|node| node.verify.as_deref()),
                    spec.map(|node| node.timeout_secs)
                        .unwrap_or(MIN_VERIFY_SECS),
                    control,
                    cwd,
                ),
                Err(_) => Ok(()),
            };
            (id, outcome, verified)
        })
        .collect();
    // Read-only sidecar: record acceptance results without altering graph state.
    let verify_trace = crate::trace::Trace::from_env(cwd);
    for (id, _, verified) in &outcomes {
        crate::trace::emit_verify(
            verify_trace.as_ref(),
            id,
            verified.is_ok(),
            verified.as_ref().err().map(String::as_str),
        );
    }
    let mut guard = lock_graph_for_wave(registration, params, generation)?;
    let started: std::collections::HashSet<String> =
        outcomes.iter().map(|(id, _, _)| id.clone()).collect();

    let (render, mut details, done_after) = {
        let graph = guard.graph_mut();
        // A cancelled wave may not have reached every chunk. Those nodes never
        // started, so restore them to `pending`: leaving them `running` would strand
        // them with no child to finish, and a later dispatch could never pick them up.
        for id in &ready {
            if !started.contains(id) {
                if let Some(node) = graph.get_mut(id) {
                    node.status = Status::Pending;
                }
            }
        }

        for (id, outcome, verified) in outcomes {
            let notes = snapshot.get(&id).and_then(|node| {
                resolve_notes_path(node.notes_file.as_deref(), cwd)
            });
            if let Some(node) = graph.get_mut(&id) {
                match (outcome, verified) {
                    (Ok(text), Ok(())) => {
                        node.status = Status::Done;
                        node.result = Some(summarize(&text));
                    }
                    (Ok(text), Err(reason)) => {
                        node.status = Status::Failed;
                        let base = summarize(&format!("{reason}\n---\n{text}"));
                        node.result = Some(format!(
                            "{base}{}",
                            failure_notes_block(notes.as_deref())
                        ));
                    }
                    (Err(error), _) => {
                        node.status = Status::Failed;
                        let base = summarize(&error);
                        node.result = Some(format!(
                            "{base}{}",
                            failure_notes_block(notes.as_deref())
                        ));
                    }
                }
            }
        }
        graph.propagate_skips();

        let done_after = graph.nodes.iter().filter(|node| node.is_done()).count();
        (graph.render(), graph.to_details(), done_after)
    };

    // Stall guard (SDD §4.3): a wave that started nodes but moved none to
    // `done` counts toward the streak. A cancelled wave that started nothing
    // is not counted.
    let newly_stalled = if started.is_empty() {
        false
    } else {
        guard
            .stall_mut()
            .record_wave(done_after.saturating_sub(done_before), stall_limit)
    };

    let mut text = format!("dispatched {} node(s)\n\n{render}", started.len());
    if newly_stalled {
        text.push_str("\n\n");
        text.push_str(&guard.stall().notice(stall_limit));
    }
    details["stall"] = guard.stall().to_details(stall_limit);
    Ok(result_with_details(&text, details))
}

/// Resolve a node's notes path against the shared cwd.
fn resolve_notes_path(notes: Option<&str>, cwd: Option<&Path>) -> Option<PathBuf> {
    let raw = notes?.trim();
    if raw.is_empty() {
        return None;
    }
    let path = Path::new(raw);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.unwrap_or_else(|| Path::new(".")).join(path)
    })
}

/// Read the last `limit` bytes of a notes file, on a char boundary. Reads only
/// a bounded window from the end so a pathologically large notes file cannot
/// be pulled into memory.
fn read_notes_tail(path: &Path, limit: usize) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    if limit == 0 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    // Extra window so the byte cut lands on a char boundary and we can skip a
    // partial first line.
    let window = (limit as u64).saturating_mul(4).max(4_096);
    let start = len.saturating_sub(window);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::new();
    file.take(window).read_to_end(&mut buf).ok()?;
    let raw = String::from_utf8_lossy(&buf);
    let text = if start > 0 {
        raw.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        raw.as_ref()
    };
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.len() <= limit {
        return Some(text.to_string());
    }
    let mut cut = text.len() - limit;
    while cut < text.len() && !text.is_char_boundary(cut) {
        cut += 1;
    }
    Some(format!("…{}", &text[cut..]))
}

/// Build the task fed to a child: continuation notes (if any) + write
/// instructions for the notes file + the node's own task.
fn child_task(node: &Node, notes_abs: Option<&Path>) -> String {
    let Some(path) = notes_abs else {
        return node.task.clone();
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = String::new();
    if let Some(prior) = read_notes_tail(path, NOTES_PREPEND_BYTES) {
        out.push_str(&format!(
            "[resume notes] {} already holds progress from an earlier attempt or a sibling node \
             (it may be stale; verify before trusting). Continue from it instead of starting over:\n\
             {prior}\n---\n\n",
            path.display()
        ));
    }
    let shown = path.display();
    out.push_str(&format!(
        "[progress notes] Append 1-3 lines to {shown} after each step: confirmed findings, \
         script/artifact paths, and the next step (for example: echo '...' >> {shown}). When you \
         are about to fail, time out, or run low on turns, flush your status to that file first — \
         the parent reads its tail if you fail. Do not paste large logs.\n\n"
    ));
    out.push_str(&node.task);
    out
}

/// Text appended to a failed node's result: the notes tail, or a marker that
/// no progress was recorded.
fn failure_notes_block(notes_abs: Option<&Path>) -> String {
    let Some(path) = notes_abs else {
        return String::new();
    };
    match read_notes_tail(path, NOTES_FAILURE_BYTES) {
        Some(notes) => format!(
            "\n\n--- notes tail: {} ---\n{notes}\n---\nTo continue: plan(update) with \
             reset=[<node id>] (optionally raise maxTurns) then dispatch again; these notes are \
             prepended to the retried task automatically.",
            path.display()
        ),
        None => format!(
            "\n\n[notes] {} is missing or empty: the child recorded no progress. Narrow the task \
             or raise maxTurns before retrying.",
            path.display()
        ),
    }
}

/// Run `ids` with at most `max_parallel` children at a time, preserving input
/// order in the returned pairs.
pub(super) fn run_wave(
    graph: &Graph,
    ids: &[String],
    max_parallel: usize,
    control: &Control,
    progress_tx: &Progress,
    parent: &crate::host::Selection,
    cwd: Option<&Path>,
) -> Vec<(String, Result<String, String>)> {
    let mut out = Vec::with_capacity(ids.len());
    let trace = crate::trace::Trace::from_env(cwd);
    let trace_ref = trace.as_ref();
    for chunk in ids.chunks(max_parallel.max(1)) {
        // Cancellation can arrive after dispatch marks the ready set running
        // but before the first chunk starts. Leave these nodes without outcomes
        // so dispatch restores them to pending instead of failing a dead branch.
        if control.is_cancelled() {
            break;
        }
        progress(
            progress_tx,
            &format!(
                "[dispatch] running {} node(s): {}",
                chunk.len(),
                chunk.join(", ")
            ),
        );
        let chunk_results = std::thread::scope(|scope| {
            let handles: Vec<(String, _)> = chunk
                .iter()
                .map(|id| {
                    let node = graph.get(id).cloned().expect("ready node exists");
                    let id = id.clone();
                    let control = control.clone();
                    let selection =
                        parent.effective(node.provider.as_deref(), node.model.as_deref());
                    // Notes first (continuation context + write instructions),
                    // then the role prompt wraps the composed task.
                    let notes = resolve_notes_path(node.notes_file.as_deref(), cwd);
                    let task = child_task(&node, notes.as_deref());
                    let role = crate::roles::resolve(node.role.as_deref(), &task);
                    let node_trace = trace_ref.map(|t| {
                        crate::trace::TraceContext::new(t, &id, "dispatch", notes.as_deref())
                    });
                    let handle = scope.spawn(move || {
                        spawn::run_with_trace(
                            &role.task,
                            node.max_turns,
                            node.timeout_secs,
                            selection.provider(),
                            selection.model(),
                            role.tools.as_deref(),
                            &control,
                            cwd,
                            trace_ref,
                            node_trace.as_ref(),
                        )
                    });
                    (id, handle)
                })
                .collect();
            handles
                .into_iter()
                .map(|(id, handle)| {
                    let outcome = handle
                        .join()
                        .unwrap_or_else(|_| Err("subagent thread panicked".into()));
                    (id, outcome)
                })
                .collect::<Vec<_>>()
        });
        out.extend(chunk_results);
        // A cancelled wave must not start the next chunk.
        if control.is_cancelled() {
            break;
        }
    }
    out
}

/// Check a node's declared acceptance criteria after its child exits.
fn verify_node(
    expect_file: Option<&str>,
    verify: Option<&str>,
    timeout_secs: u64,
    control: &Control,
    cwd: Option<&Path>,
) -> Result<(), String> {
    if let Some(file) = expect_file {
        let resolved = cwd.unwrap_or_else(|| Path::new(".")).join(file);
        if !resolved.exists() {
            return Err(format!("expected file was not produced: {file}"));
        }
    }
    if let Some(command) = verify {
        run_verify_command(command, timeout_secs, control, cwd)?;
    }
    Ok(())
}

/// Run a node's `verify` shell command with the same timeout setting and
/// cancellation control as its child, using a fresh verification deadline.
///
/// It used to be a bare `.status()`: a hanging acceptance command blocked
/// `dispatch` (and the graph lock) forever, and an inherited stdout/stderr could
/// corrupt the host's own stdio. Output is now captured and bounded, so a
/// timeout or a failed command surfaces as a clear node result.
fn run_verify_command(
    command: &str,
    timeout_secs: u64,
    control: &Control,
    cwd: Option<&Path>,
) -> Result<(), String> {
    control.check()?;
    #[cfg(windows)]
    let mut command_builder = {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("cmd.exe");
        // cmd.exe needs its own quoting, not Command::arg's C-style escaping.
        // /S strips the outer pair while retaining quotes inside the script.
        cmd.args(["/D", "/S", "/C"])
            .raw_arg(format!("\"{command}\""));
        cmd
    };
    #[cfg(not(windows))]
    let mut command_builder = {
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    if let Some(cwd) = cwd {
        command_builder.current_dir(cwd);
    }
    command_builder
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let (mut child, tree) = spawn::spawn_command(&mut command_builder)
        .map_err(|err| format!("could not run verification command: {err}"))?;

    let stdout = child.stdout.take().map(spawn::spawn_reader);
    let stderr = child.stderr.take().map(spawn::spawn_reader);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        if control.is_cancelled() {
            spawn::kill_and_reap(&mut child, &tree);
            return Err("verification cancelled".into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            spawn::kill_and_reap(&mut child, &tree);
            return Err(format!("verification timed out after {timeout_secs}s"));
        }
        match spawn::wait_child(&mut child, remaining.min(POLL_SLICE)) {
            Ok(Some(status)) => {
                let out = match spawn::collect_reader(stdout, deadline, control) {
                    Ok(text) => text,
                    Err(error) => {
                        spawn::kill_and_reap(&mut child, &tree);
                        return Err(error);
                    }
                };
                let err = match spawn::collect_reader(stderr, deadline, control) {
                    Ok(text) => text,
                    Err(error) => {
                        spawn::kill_and_reap(&mut child, &tree);
                        return Err(error);
                    }
                };
                if !status.success() {
                    let detail = if err.trim().is_empty() { out } else { err };
                    return Err(format!(
                        "verification command failed: {command}: {}",
                        truncate_detail(&detail)
                    ));
                }
                return Ok(());
            }
            Ok(None) => continue,
            Err(err) => {
                spawn::kill_and_reap(&mut child, &tree);
                return Err(format!("verification wait failed: {err}"));
            }
        }
    }
}

/// Bound a verification command's captured output before it reaches the model.
fn truncate_detail(text: &str) -> String {
    const LIMIT: usize = 2_000;
    if text.len() <= LIMIT {
        return text.trim().to_string();
    }
    let mut end = LIMIT;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", text[..end].trim_end())
}

fn summarize(text: &str) -> String {
    if text.len() <= RESULT_SUMMARY_BYTES {
        return text.to_string();
    }
    let mut end = RESULT_SUMMARY_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn verify_command_supports_quoted_file_paths() {
        let path =
            std::env::temp_dir().join(format!("rpi verify quoted {}.txt", std::process::id()));
        let command = format!("echo verified>\"{}\"", path.display());
        let result = run_verify_command(&command, 5, &Control::default(), None);
        let contents = std::fs::read_to_string(&path);
        let _ = std::fs::remove_file(path);
        assert!(result.is_ok(), "quoted verification failed: {result:?}");
        assert_eq!(contents.unwrap().trim(), "verified");
    }

    #[test]
    fn summarize_bounds_and_stays_char_safe() {
        assert_eq!(summarize("ok"), "ok");
        let long = "あ".repeat(RESULT_SUMMARY_BYTES);
        let text = summarize(&long);
        assert!(text.ends_with('…'));
        assert!(text.len() <= RESULT_SUMMARY_BYTES + '…'.len_utf8());
    }

    #[test]
    fn verify_node_checks_declared_files() {
        assert!(verify_node(None, None, 5, &Control::default(), None).is_ok());
        assert!(verify_node(Some("Cargo.toml"), None, 5, &Control::default(), None).is_ok());
        assert!(verify_node(
            Some("no-such-file-orchestrator.txt"),
            None,
            5,
            &Control::default(),
            None
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn verify_node_runs_declared_commands() {
        assert!(verify_node(None, Some("true"), 5, &Control::default(), None).is_ok());
        assert!(verify_node(None, Some("false"), 5, &Control::default(), None).is_err());
    }

    /// Regression: a hanging acceptance command used to block `dispatch` — and
    /// the graph lock — forever. It must give up at the node's budget.
    #[cfg(unix)]
    #[test]
    fn verify_command_times_out_instead_of_blocking_forever() {
        let started = Instant::now();
        let error = verify_node(None, Some("sleep 30"), 1, &Control::default(), None).unwrap_err();
        assert!(error.contains("timed out"), "got: {error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "verify ignored its timeout: {:?}",
            started.elapsed()
        );
    }

    /// Regression: a cancelled call must abandon a running acceptance command.
    #[cfg(unix)]
    #[test]
    fn verify_command_observes_cancellation() {
        let control = Control::default();
        let canceller = control.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            canceller.cancel();
        });
        let started = Instant::now();
        let error = verify_node(None, Some("sleep 30"), 30, &control, None).unwrap_err();
        let _ = handle.join();
        assert!(error.contains("cancelled"), "got: {error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "cancel took too long: {:?}",
            started.elapsed()
        );
    }

    fn temp_notes_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zerg-dispatch-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn child_task_prepends_existing_notes_and_injects_write_path() {
        let dir = temp_notes_dir("child-task");
        let notes = dir.join("NOTES.md");
        std::fs::write(&notes, "found RCE via /api; script at rce2.py\n").unwrap();
        let node = Node::from_value(&serde_json::json!({"id":"n1","task":"solve X"})).unwrap();

        let composed = child_task(&node, Some(&notes));
        assert!(composed.contains("[resume notes]"), "{composed}");
        assert!(composed.contains("found RCE via /api"), "{composed}");
        assert!(composed.contains("[progress notes]"), "{composed}");
        assert!(composed.ends_with("solve X"), "{composed}");

        // No notes file yet: no resume prefix, but still the write instruction.
        let fresh = dir.join("fresh.md");
        let first = child_task(&node, Some(&fresh));
        assert!(!first.contains("[resume notes]"), "{first}");
        assert!(first.contains("[progress notes]"), "{first}");
        assert!(first.contains(&fresh.display().to_string()), "{first}");
        assert!(first.ends_with("solve X"), "{first}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failure_notes_block_reports_tail_or_missing_marker() {
        let dir = temp_notes_dir("failure");
        let notes = dir.join("NOTES.md");
        assert!(failure_notes_block(Some(&notes)).contains("missing or empty"));

        std::fs::write(&notes, "step1 ok\nstep2 pending\n").unwrap();
        let block = failure_notes_block(Some(&notes));
        assert!(block.contains("step2 pending"), "{block}");
        assert!(block.contains("reset="), "{block}");

        assert_eq!(failure_notes_block(None), "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn read_notes_tail_is_bounded_and_char_safe() {
        let dir = temp_notes_dir("tail");
        let notes = dir.join("NOTES.md");
        std::fs::write(&notes, "あ".repeat(400)).unwrap();
        let tail = read_notes_tail(&notes, 100).unwrap();
        assert!(tail.starts_with('…'), "{tail}");
        assert!(tail.len() <= 100 + '…'.len_utf8());
        assert!(std::fs::read_to_string(&notes).unwrap().ends_with(tail.trim_start_matches('…')));
        assert_eq!(read_notes_tail(&dir.join("absent.md"), 100), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_node_result_carries_notes_tail_and_defaults_notes_path() {
        let dir = temp_notes_dir("failed-result");
        let notes = dir.join("NOTES.md");
        std::fs::write(&notes, "line1: got shell\nline2: flag not read yet\n").unwrap();
        let registration = Registration::default();
        let control = Control::default();
        let progress = std::sync::mpsc::channel().0;
        let set = serde_json::json!({
            "action": "set",
            "nodes": [
                {"id": "n1", "task": "solve", "notesFile": notes.to_string_lossy()},
                {"id": "n2", "task": "other"}
            ]
        });
        crate::plan::plan(&registration, &set, &control, &progress).unwrap();
        let wave = serde_json::json!({});
        dispatch_with(
            &registration,
            &wave,
            &control,
            &progress,
            |_graph, ready, _, _, _, _, _| {
                ready
                    .iter()
                    .map(|id| {
                        if id == "n1" {
                            (id.clone(), Err("expected file was not produced: FLAGS.txt".into()))
                        } else {
                            (id.clone(), Ok("done".into()))
                        }
                    })
                    .collect()
            },
        )
        .unwrap();
        let state = lock_graph(&registration, &wave);
        let failed = state.graph().get("n1").unwrap();
        assert_eq!(failed.status, Status::Failed);
        let result = failed.result.as_deref().unwrap();
        assert!(result.contains("expected file was not produced"), "{result}");
        assert!(result.contains("line2: flag not read yet"), "{result}");
        assert!(result.contains("reset="), "{result}");
        let done = state.graph().get("n2").unwrap();
        assert_eq!(done.status, Status::Done);
        assert_eq!(
            done.notes_file.as_deref(),
            Some(crate::graph::default_notes_file("n2").as_str())
        );
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Regression: a failed acceptance command must report its captured output
    /// rather than inheriting the host's stdio and losing the diagnostic.
    #[cfg(unix)]
    #[test]
    fn verify_command_reports_captured_output() {
        let error = verify_node(
            None,
            Some("echo boom >&2; exit 3"),
            5,
            &Control::default(),
            None,
        )
        .unwrap_err();
        assert!(error.contains("boom"), "stderr not captured: {error}");
    }

    /// Regression: nodes whose chunk was never reached during a cancelled wave
    /// used to stay `running` forever and could never be dispatched again.
    #[test]
    fn cancelled_wave_restores_unstarted_nodes_to_pending() {
        let mut graph = Graph::from_nodes_value(&serde_json::json!([
            {"id": "a", "task": "a"},
            {"id": "b", "task": "b"}
        ]))
        .unwrap();
        for id in ["a", "b"] {
            graph.get_mut(id).unwrap().status = Status::Running;
        }
        // Only `a` produced an outcome; `b`'s chunk never started.
        let ready = vec!["a".to_string(), "b".to_string()];
        let started: std::collections::HashSet<&String> = [&ready[0]].into_iter().collect();
        for id in &ready {
            if !started.contains(id) {
                if let Some(node) = graph.get_mut(id) {
                    node.status = Status::Pending;
                }
            }
        }
        assert_eq!(graph.get("a").unwrap().status, Status::Running);
        assert_eq!(graph.get("b").unwrap().status, Status::Pending);
        // The restored node is schedulable again, so the wave can resume.
        assert_eq!(graph.ready(), vec!["b".to_string()]);
    }
}
