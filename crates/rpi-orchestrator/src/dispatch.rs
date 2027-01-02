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
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DEFAULT_MAX_PARALLEL: usize = 4;
const MAX_PARALLEL_CAP: usize = 16;
/// Upper bound for `dispatch(waitSecs=...)`.
const MAX_WAIT_SECS: u64 = 600;
/// Error text when the graph or session moved on while a wave was in flight.
const STALE_WAVE: &str =
    "plan or session changed while dispatch was running; stale results discarded";
const RESULT_SUMMARY_BYTES: usize = 2_000;
/// How much of an existing notes file is prepended to a retried node's task.
const NOTES_PREPEND_BYTES: usize = 3_000;
/// How much of an earlier result file is prepended to a retried node's task.
const RESULT_PREPEND_BYTES: usize = 1_200;
/// How much of a failed node's notes file is returned to the parent.
const NOTES_FAILURE_BYTES: usize = 3_000;
/// Minimum notes size (bytes) considered usable progress for failure triage.
const PROGRESS_NOTES_MIN_BYTES: u64 = 200;
/// How much of a node's sibling result file is returned to the parent.
const RESULT_FILE_BYTES: usize = 1_800;
/// Stdout placeholder emitted by the child CLI when it produced no final text.
const CHILD_EMPTY_REPORT: &str = "[child exited successfully without a final text report]";
/// Env var: name of the per-node result file written next to its notes file.
/// Must be a bare file name; unset/blank/unsafe values fall back to the default.
const RESULT_FILE_ENV: &str = "RPI_ORCHESTRATOR_RESULT_FILE";
const DEFAULT_RESULT_FILE: &str = "RESULT.md";
/// Env var: file listing candidates already rejected by the grader. Resolved
/// next to a node's notes file or up to two directories above it so sibling
/// nodes and retries on the same resource see the same list.
const REJECTED_FILE_ENV: &str = "RPI_ORCHESTRATOR_REJECTED_FILE";
const DEFAULT_REJECTED_FILE: &str = "rejected.jsonl";
/// How much of the rejected-candidate list is prepended to a node's task.
const REJECTED_PREPEND_BYTES: usize = 800;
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
    control.check()?;
    let wait_secs = match params.get("waitSecs") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .ok_or_else(|| "waitSecs must be a non-negative integer (0..600)".to_string())?
                .min(MAX_WAIT_SECS),
        ),
    };
    let has_wave = {
        let guard = lock_graph(registration, params);
        guard.wave().is_some()
    };
    if has_wave || wait_secs.is_some() {
        return dispatch_wave(
            registration,
            params,
            control,
            progress_tx,
            wait_secs,
            &launch_child,
        );
    }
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
    // Read-only sidecar: record acceptance results without altering graph state.
    let verify_trace = crate::trace::Trace::from_env(cwd);
    let outcomes: Vec<_> = outcomes
        .into_iter()
        .map(|(id, outcome)| {
            let (outcome, verified) = prepare_outcome(&snapshot, &id, outcome, control, cwd);
            emit_verify_trace(verify_trace.as_ref(), &id, &verified);
            (id, outcome, verified)
        })
        .collect();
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
                restore_pending(graph, id);
            }
        }

        for (id, outcome, verified) in outcomes {
            apply_node_outcome(graph, &snapshot, &id, outcome, verified, cwd);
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

/// Shared per-node post-processing before a result is written to the graph:
/// read back the child's result file and run its acceptance checks. Runs shell
/// commands, so callers must hold no graph lock.
fn prepare_outcome(
    snapshot: &Graph,
    id: &str,
    outcome: Result<String, String>,
    control: &Control,
    cwd: Option<&Path>,
) -> (Result<String, String>, Result<(), String>) {
    let spec = snapshot.get(id);
    // The bounded result-file appendix is attached by `apply_node_outcome`
    // AFTER `summarize`, so it is never truncated by the main text's byte cap.
    let outcome = match outcome {
        Ok(text) => Ok(text),
        Err(err) => Err(err),
    };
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
    (outcome, verified)
}

fn emit_verify_trace(trace: Option<&crate::trace::Trace>, id: &str, verified: &Result<(), String>) {
    crate::trace::emit_verify(
        trace,
        id,
        verified.is_ok(),
        verified.as_ref().err().map(String::as_str),
    );
}

/// Write one node's final status and result into the graph.
fn apply_node_outcome(
    graph: &mut Graph,
    snapshot: &Graph,
    id: &str,
    outcome: Result<String, String>,
    verified: Result<(), String>,
    cwd: Option<&Path>,
) {
    let notes = snapshot
        .get(id)
        .and_then(|node| resolve_notes_path(node.notes_file.as_deref(), cwd));
    let Some(node) = graph.get_mut(id) else {
        return;
    };
    let appendix = result_file_appendix(notes.as_deref());
    match (outcome, verified) {
        (Ok(text), Ok(())) => {
            node.status = Status::Done;
            let main = if text.trim() == CHILD_EMPTY_REPORT {
                String::new()
            } else {
                summarize(&text)
            };
            node.result = Some(format!("{main}{appendix}"));
        }
        (Ok(text), Err(reason)) => {
            node.status = Status::Failed;
            let base = summarize(&format!("{reason}\n---\n{text}"));
            let prefix = failure_diagnosis_prefix(notes.as_deref());
            node.result = Some(format!(
                "{prefix}{base}{}{appendix}",
                failure_notes_block(notes.as_deref())
            ));
        }
        (Err(error), _) => {
            node.status = Status::Failed;
            let base = summarize(&error);
            let prefix = failure_diagnosis_prefix(notes.as_deref());
            node.result = Some(format!(
                "{prefix}{base}{}{appendix}",
                failure_notes_block(notes.as_deref())
            ));
        }
    }
}

/// A node whose child never started goes back to the ready pool.
fn restore_pending(graph: &mut Graph, id: &str) {
    if let Some(node) = graph.get_mut(id) {
        if node.status == Status::Running {
            node.status = Status::Pending;
        }
    }
}

/// A child outcome as seen by the polling job.
enum ChildOutcome {
    /// The child thread ran (its result may still be an error).
    Ran(Result<String, String>),
    /// The thread never got a concurrency slot (cancelled while queued).
    Skipped,
}

/// One in-flight wave, kept in the graph state so the next `dispatch` call can
/// keep polling it (and teardown can cancel it).
pub(crate) struct WaveJob {
    generation: u64,
    control: Control,
    snapshot: Graph,
    ready: Vec<String>,
    handles: Vec<(String, JoinHandle<ChildOutcome>)>,
    ran_count: usize,
    done_before: usize,
    stall_limit: u32,
    cwd: Option<PathBuf>,
}

impl WaveJob {
    /// Kill every child of this wave (registration stop / session switch).
    pub(crate) fn cancel(&self) {
        self.control.cancel();
    }
}

/// Concurrency permits for one wave: at most `maxParallel` children run at
/// once, and a freed slot is handed to the next queued child immediately
/// (no chunk barrier).
struct Slots {
    permits: Mutex<usize>,
    changed: Condvar,
}

impl Slots {
    fn new(count: usize) -> Arc<Self> {
        Arc::new(Self {
            permits: Mutex::new(count.max(1)),
            changed: Condvar::new(),
        })
    }

    fn acquire(self: &Arc<Self>, control: &Control) -> Option<Permit> {
        let mut permits = self.permits.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if control.is_cancelled() {
                return None;
            }
            if *permits > 0 {
                *permits -= 1;
                return Some(Permit(self.clone()));
            }
            let (guard, _) = self
                .changed
                .wait_timeout(permits, POLL_SLICE)
                .unwrap_or_else(|p| p.into_inner());
            permits = guard;
        }
    }
}

struct Permit(Arc<Slots>);

impl Drop for Permit {
    fn drop(&mut self) {
        let mut permits = self.0.permits.lock().unwrap_or_else(|p| p.into_inner());
        *permits += 1;
        self.0.changed.notify_one();
    }
}

/// Everything a launcher needs to start one child for a wave. Owned so the
/// production launcher can move it into a detached thread.
struct Launch {
    id: String,
    node: Node,
    notes: Option<PathBuf>,
    cwd: Option<PathBuf>,
    selection: crate::host::Selection,
    control: Control,
    slots: Arc<Slots>,
    trace: Option<crate::trace::Trace>,
}

type ChildLauncher = dyn Fn(Launch) -> JoinHandle<ChildOutcome>;
type AppliedOutcome = (String, Result<String, String>, Result<(), String>);

/// Start one wave child on its own thread. The thread blocks on a concurrency
/// permit before spawning the `rpi` subprocess, so queued nodes wait without
/// pinning a slot.
fn launch_child(launch: Launch) -> JoinHandle<ChildOutcome> {
    let Launch {
        id,
        node,
        notes,
        cwd,
        selection,
        control,
        slots,
        trace,
    } = launch;
    let task = child_task(&node, notes.as_deref());
    let role = crate::roles::resolve(node.role.as_deref(), &task);
    let thread_name = format!(
        "rpi-wave-{}",
        id.replace(|c: char| !c.is_ascii_alphanumeric(), "_")
    );
    std::thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            let Some(_permit) = slots.acquire(&control) else {
                return ChildOutcome::Skipped;
            };
            let node_trace = trace.as_ref().map(|trace| {
                crate::trace::TraceContext::new(trace, &id, "dispatch", notes.as_deref())
            });
            ChildOutcome::Ran(spawn::run_with_trace(
                &role.task,
                node.max_turns,
                node.timeout_secs,
                selection.provider(),
                selection.model(),
                role.tools.as_deref(),
                &control,
                cwd.as_deref(),
                trace.as_ref(),
                node_trace.as_ref(),
            ))
        })
        .unwrap_or_else(|err| {
            std::thread::spawn(move || {
                ChildOutcome::Ran(Err(format!("failed to start wave thread: {err}")))
            })
        })
}

/// Job-backed dispatch: `waitSecs` bounds how long this call blocks, and a
/// wave that outlives the call stays in the graph state for the next poll.
fn dispatch_wave(
    registration: &Registration,
    params: &Value,
    control: &Control,
    progress_tx: &Progress,
    wait_secs: Option<u64>,
    launch: &ChildLauncher,
) -> Result<String, String> {
    let max_parallel = params
        .get("maxParallel")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_MAX_PARALLEL as u64)
        .clamp(1, MAX_PARALLEL_CAP as u64) as usize;
    let stall_limit = crate::stall::configured_limit();
    {
        let mut guard = lock_graph(registration, params);
        if guard.wave().is_some() {
            drop(guard);
            return poll_wave(registration, params, control, wait_secs);
        }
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
        let done_before;
        let ready;
        {
            let graph = guard.graph_mut();
            if graph.nodes.is_empty() {
                return Err("no plan yet: call plan(action=set, nodes=[...]) first".into());
            }
            ready = graph.ready();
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
            done_before = graph.nodes.iter().filter(|node| node.is_done()).count();
            for id in &ready {
                if let Some(node) = graph.get_mut(id) {
                    node.status = Status::Running;
                    // Materialize the notes path now so the snapshot, the child
                    // task and the result readback agree on one file.
                    if node.notes_file.is_none() {
                        node.notes_file = Some(default_notes_file(&node.id));
                    }
                }
            }
        }
        let snapshot = guard.graph().clone();
        let parent = crate::host::parent_selection(registration.host.as_ref(), params);
        let cwd = crate::host::tool_cwd(params).map(Path::to_path_buf);
        let wave_control = registration.stop.for_worker();
        let slots = Slots::new(max_parallel);
        let trace = crate::trace::Trace::from_env(cwd.as_deref());
        progress(
            progress_tx,
            &format!(
                "[dispatch] running {} node(s): {}",
                ready.len(),
                ready.join(", ")
            ),
        );
        let mut handles = Vec::with_capacity(ready.len());
        for id in &ready {
            let node = snapshot
                .get(id)
                .cloned()
                .ok_or_else(|| format!("ready node vanished: {id}"))?;
            let notes = resolve_notes_path(node.notes_file.as_deref(), cwd.as_deref());
            let selection = parent.effective(node.provider.as_deref(), node.model.as_deref());
            let handle = launch(Launch {
                id: id.clone(),
                node,
                notes,
                cwd: cwd.clone(),
                selection,
                control: wave_control.clone(),
                slots: slots.clone(),
                trace: trace.clone(),
            });
            handles.push((id.clone(), handle));
        }
        guard.set_wave(WaveJob {
            generation,
            control: wave_control,
            snapshot,
            ready,
            handles,
            ran_count: 0,
            done_before,
            stall_limit,
            cwd,
        });
    }
    poll_wave(registration, params, control, wait_secs)
}

/// Drain finished children of the in-flight wave, verify and write them to the
/// graph. Returns early with a partial report when `waitSecs` runs out.
fn poll_wave(
    registration: &Registration,
    params: &Value,
    control: &Control,
    wait_secs: Option<u64>,
) -> Result<String, String> {
    let deadline = wait_secs.map(|secs| Instant::now() + Duration::from_secs(secs));
    let mut cancelled = false;
    loop {
        // Cancelling the waiting call cancels the wave it is waiting on.
        if control.is_cancelled() && !cancelled {
            cancelled = true;
            let guard = lock_graph(registration, params);
            if let Some(job) = guard.wave() {
                job.cancel();
            }
        }
        let (finished, remaining, snapshot, cwd, total, stall_limit, done_before, generation) = {
            let mut guard = lock_graph(registration, params);
            let current_generation = guard.generation();
            let Some(job) = guard.wave_mut() else {
                return Err(STALE_WAVE.into());
            };
            if job.generation != current_generation {
                return Err(STALE_WAVE.into());
            }
            let (done, pending): (Vec<_>, Vec<_>) = job
                .handles
                .drain(..)
                .partition(|(_, handle)| handle.is_finished());
            job.handles = pending;
            let finished: Vec<(String, ChildOutcome)> = done
                .into_iter()
                .map(|(id, handle)| {
                    let outcome = handle.join().unwrap_or_else(|_| {
                        ChildOutcome::Ran(Err("subagent thread panicked".into()))
                    });
                    (id, outcome)
                })
                .collect();
            (
                finished,
                job.handles.len(),
                job.snapshot.clone(),
                job.cwd.clone(),
                job.ready.len(),
                job.stall_limit,
                job.done_before,
                job.generation,
            )
        };
        // Acceptance commands run outside the graph lock.
        let mut applied: Vec<AppliedOutcome> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        if !finished.is_empty() {
            let trace = crate::trace::Trace::from_env(cwd.as_deref());
            for (id, child) in finished {
                match child {
                    ChildOutcome::Skipped => skipped.push(id),
                    ChildOutcome::Ran(result) => {
                        let (outcome, verified) =
                            prepare_outcome(&snapshot, &id, result, control, cwd.as_deref());
                        emit_verify_trace(trace.as_ref(), &id, &verified);
                        applied.push((id, outcome, verified));
                    }
                }
            }
        }
        let mut guard = lock_graph_for_wave(registration, params, generation)?;
        let ran_here = applied.len();
        {
            let graph = guard.graph_mut();
            for id in &skipped {
                restore_pending(graph, id);
            }
            for (id, outcome, verified) in applied {
                apply_node_outcome(graph, &snapshot, &id, outcome, verified, cwd.as_deref());
            }
            if ran_here > 0 || !skipped.is_empty() {
                graph.propagate_skips();
            }
        }
        let Some(job) = guard.wave_mut() else {
            return Err(STALE_WAVE.into());
        };
        job.ran_count += ran_here;
        if remaining == 0 {
            let ran_count = job.ran_count;
            let _ = guard.take_wave();
            let done_after = guard
                .graph()
                .nodes
                .iter()
                .filter(|node| node.is_done())
                .count();
            // Stall guard: a wave that started nodes but moved none to `done`
            // counts toward the streak; a wave that started nothing does not.
            let newly_stalled = if ran_count == 0 {
                false
            } else {
                guard
                    .stall_mut()
                    .record_wave(done_after.saturating_sub(done_before), stall_limit)
            };
            let render = guard.graph().render();
            let mut details = guard.graph().to_details();
            let mut text = format!("dispatched {ran_count} node(s)\n\n{render}");
            if newly_stalled {
                text.push_str("\n\n");
                text.push_str(&guard.stall().notice(stall_limit));
            }
            details["stall"] = guard.stall().to_details(stall_limit);
            return Ok(result_with_details(&text, details));
        }
        let settle_now =
            cancelled || wait_secs == Some(0) || deadline.is_some_and(|end| Instant::now() >= end);
        if settle_now {
            let running: Vec<String> = job.handles.iter().map(|(id, _)| id.clone()).collect();
            let render = guard.graph().render();
            let mut details = guard.graph().to_details();
            details["stall"] = guard.stall().to_details(stall_limit);
            details["running"] = serde_json::json!(running);
            let settled = total - running.len();
            let text = format!(
                "dispatched {total} node(s); {settled} settled, {} still running ({})\n\
                 Call dispatch again (with waitSecs, or without it to block until the wave ends) \
                 to collect the remaining results; other tools may be used in the meantime.\n\n{render}",
                running.len(),
                running.join(", ")
            );
            return Ok(result_with_details(&text, details));
        }
        drop(guard);
        let nap = deadline
            .map(|end| {
                end.saturating_duration_since(Instant::now())
                    .min(POLL_SLICE)
            })
            .unwrap_or(POLL_SLICE);
        if !nap.is_zero() {
            std::thread::sleep(nap);
        }
    }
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

/// Build the task fed to a child: continuation notes/result (if any), write
/// instructions for the notes file, the turn-budget and result-file contract,
/// and the node's own task. Everything dynamic is appended here (never in the
/// system prompt) so the shared prefix stays cacheable.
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
    let result_path = result_file_path(Some(path));
    if let Some(result_path) = result_path.as_deref() {
        if let Some(prior_result) = read_notes_tail(result_path, RESULT_PREPEND_BYTES) {
            out.push_str(&format!(
                "[resume result] {} already holds the conclusion of an earlier attempt or a \
                 sibling node (it may be stale; verify before trusting, and do not repeat work \
                 it already disproved). Continue from it:\n{prior_result}\n---\n\n",
                result_path.display()
            ));
        }
    }
    if let Some(rejected_path) = rejected_file_path(Some(path)) {
        if let Some(rejected) = read_notes_tail(&rejected_path, REJECTED_PREPEND_BYTES) {
            out.push_str(&format!(
                "[rejected candidates] {} lists candidates already rejected by the grader; do not \
                 submit or retry them — look for a different path instead:\n{rejected}\n---\n\n",
                rejected_path.display()
            ));
        }
    }
    let shown = path.display();
    out.push_str(&format!(
        "[progress notes] Append 1-3 lines to {shown} after each step: confirmed findings, \
         script/artifact paths, and the next step (for example: echo '...' >> {shown}). When you \
         are about to fail, time out, or run low on turns, flush your status to that file first — \
         the parent reads its tail if you fail. Do not paste large logs.\n\n"
    ));
    if let Some(result_path) = result_path.as_deref() {
        out.push_str(&format!(
            "[result file] This run allows at most {} model turns. Write {} EARLY: as soon as \
             you have used about 60% of the turn budget (or before any long/expensive command), \
             write an initial version (overwrite, do not append); update it again at about 80% \
             of the turn budget and once more right before finishing. Even if blocked, timed out, \
             or out of turns, it must contain outcome (done / partial / blocked), concrete \
             results with evidence for each claim, artifact paths, and up to 3 next hypotheses \
             if unfinished. Never finish without this file: the parent's acceptance requires it \
             and a missing file fails the whole node even if your notes hold progress. The parent \
             reads it automatically.\n\n",
            node.max_turns,
            result_path.display()
        ));
    }
    out.push_str(&node.task);
    out
}

/// Configured result-file name: a bare file name, never a path.
fn result_file_name() -> String {
    let raw = std::env::var(RESULT_FILE_ENV).ok();
    result_file_name_from(raw.as_deref())
}

fn result_file_name_from(raw: Option<&str>) -> String {
    let candidate = raw.unwrap_or("").trim();
    let safe = !candidate.is_empty()
        && candidate != "."
        && candidate != ".."
        && !candidate.contains(['/', '\\']);
    if safe {
        candidate.to_string()
    } else {
        DEFAULT_RESULT_FILE.to_string()
    }
}

/// Path of the sibling result file next to a node's notes file.
fn result_file_path(notes_abs: Option<&Path>) -> Option<PathBuf> {
    Some(notes_abs?.parent()?.join(result_file_name()))
}

/// Configured rejected-candidate file name (bare, never a path).
fn rejected_file_name() -> String {
    let raw = std::env::var(REJECTED_FILE_ENV).ok();
    let candidate = raw.unwrap_or_default();
    rejected_file_name_from(Some(&candidate))
}

fn rejected_file_name_from(raw: Option<&str>) -> String {
    let candidate = raw.unwrap_or("").trim();
    let safe = !candidate.is_empty()
        && candidate != "."
        && candidate != ".."
        && !candidate.contains(['/', '\\']);
    if safe {
        candidate.to_string()
    } else {
        DEFAULT_REJECTED_FILE.to_string()
    }
}

/// Find the shared rejected-candidate file: the configured name in the notes
/// file's directory or up to two levels above it (for per-resource and
/// per-node layouts). Returns `None` when no such file exists.
fn rejected_file_path(notes_abs: Option<&Path>) -> Option<PathBuf> {
    let name = rejected_file_name();
    let mut dir = notes_abs?.parent();
    for _ in 0..3 {
        let candidate = dir?.join(&name);
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = dir?.parent();
    }
    None
}

/// Bounded `[result file]` appendix attached after the main text is summarized
/// so a turn-limited, timed-out or failed child's conclusion survives intact.
fn result_file_appendix(notes_abs: Option<&Path>) -> String {
    let Some(path) = result_file_path(notes_abs) else {
        return String::new();
    };
    let Some(content) = read_notes_tail(&path, RESULT_FILE_BYTES) else {
        return String::new();
    };
    format!("\n\n[result file] {}\n{content}", path.display())
}

/// Prefix for a failed node's result, separating "progress recorded but
/// acceptance failed" from "no usable progress", without changing `Status`.
fn failure_diagnosis_prefix(notes_abs: Option<&Path>) -> &'static str {
    let has_progress = notes_abs
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| meta.len() >= PROGRESS_NOTES_MIN_BYTES)
        .unwrap_or(false);
    if has_progress {
        "[failed-with-progress: notes hold usable progress; read the tail, resume with a new \
         hypothesis and keep or lower maxTurns] "
    } else {
        "[failed-no-progress: no usable notes; narrow the task or switch to another task] "
    }
}

/// Text appended to a failed node's result: the notes tail, or a marker that
/// no progress was recorded.
fn failure_notes_block(notes_abs: Option<&Path>) -> String {
    let Some(path) = notes_abs else {
        return String::new();
    };
    match read_notes_tail(path, NOTES_FAILURE_BYTES) {
        Some(notes) => format!(
            "\n\n--- notes tail: {} ---\n{notes}\n---\nTo continue: read the tail, change the \
             hypothesis, then plan(update) with reset=[<node id>] (keep or lower maxTurns) and \
             dispatch again; these notes are prepended to the retried task automatically.",
            path.display()
        ),
        None => format!(
            "\n\n[notes] {} is missing or empty: the child recorded no progress. Narrow the task \
             or switch to another task before retrying.",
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
    fn result_file_name_defaults_and_rejects_paths() {
        assert_eq!(result_file_name_from(None), "RESULT.md");
        assert_eq!(result_file_name_from(Some("  ")), "RESULT.md");
        assert_eq!(result_file_name_from(Some(".")), "RESULT.md");
        assert_eq!(result_file_name_from(Some("..")), "RESULT.md");
        assert_eq!(result_file_name_from(Some("../x.md")), "RESULT.md");
        assert_eq!(result_file_name_from(Some("a/b.md")), "RESULT.md");
        assert_eq!(result_file_name_from(Some(" OUT.md ")), "OUT.md");
    }

    #[test]
    fn result_file_appendix_survives_summary_cap_and_failure() {
        let dir = temp_notes_dir("result-file");
        let notes = dir.join("NOTES.md");
        let result = dir.join("RESULT.md");
        std::fs::write(&result, "outcome: partial\nnext: check cert v2\n").unwrap();
        let mut graph = Graph::from_nodes_value(&serde_json::json!([
            {"id": "n1", "task": "solve X", "notesFile": notes.to_string_lossy()}
        ]))
        .unwrap();
        let snapshot = graph.clone();

        // A long error (turn/time limit plus transport detail) used to push the
        // appended RESULT.md past summarize's byte cap.
        apply_node_outcome(
            &mut graph,
            &snapshot,
            "n1",
            Err("x".repeat(RESULT_SUMMARY_BYTES + 500)),
            Ok(()),
            None,
        );
        let text = graph.get("n1").unwrap().result.as_deref().unwrap();
        assert!(text.contains("[result file]"), "{text}");
        assert!(text.contains("next: check cert v2"), "{text}");
        assert_eq!(graph.get("n1").unwrap().status, Status::Failed);

        apply_node_outcome(
            &mut graph,
            &snapshot,
            "n1",
            Ok(CHILD_EMPTY_REPORT.to_string()),
            Ok(()),
            None,
        );
        let text = graph.get("n1").unwrap().result.as_deref().unwrap();
        assert!(!text.contains("without a final text report"), "{text}");
        assert!(text.contains("next: check cert v2"), "{text}");
        assert_eq!(graph.get("n1").unwrap().status, Status::Done);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn child_task_prepends_existing_notes_and_injects_write_path() {
        let dir = temp_notes_dir("child-task");
        let notes = dir.join("NOTES.md");
        std::fs::write(&notes, "found RCE via /api; script at rce2.py\n").unwrap();
        let result = dir.join("RESULT.md");
        std::fs::write(&result, "outcome: partial\nnext: check cert v2\n").unwrap();
        let node = Node::from_value(&serde_json::json!({"id":"n1","task":"solve X","maxTurns":24}))
            .unwrap();

        let composed = child_task(&node, Some(&notes));
        assert!(composed.contains("[resume notes]"), "{composed}");
        assert!(composed.contains("found RCE via /api"), "{composed}");
        assert!(composed.contains("[resume result]"), "{composed}");
        assert!(composed.contains("next: check cert v2"), "{composed}");
        assert!(composed.contains("[progress notes]"), "{composed}");
        assert!(composed.contains("at most 24 model turns"), "{composed}");
        assert!(
            composed.contains("about 80% of the turn budget"),
            "{composed}"
        );
        assert!(
            composed.contains("about 60% of the turn budget")
                && composed.contains("Never finish without this file"),
            "{composed}"
        );
        assert!(composed.ends_with("solve X"), "{composed}");

        // No notes file yet: no resume prefix, but still the write instruction
        // and the turn budget.
        let fresh = dir.join("fresh").join("fresh.md");
        let fresh_node =
            Node::from_value(&serde_json::json!({"id":"n2","task":"solve Y"})).unwrap();
        let first = child_task(&fresh_node, Some(&fresh));
        assert!(!first.contains("[resume notes]"), "{first}");
        assert!(!first.contains("[resume result]"), "{first}");
        assert!(first.contains("[progress notes]"), "{first}");
        assert!(first.contains(&fresh.display().to_string()), "{first}");
        assert!(first.contains("at most 8 model turns"), "{first}");
        assert!(first.ends_with("solve Y"), "{first}");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn child_task_prepends_shared_rejected_candidates() {
        let dir = temp_notes_dir("rejected");
        let task_dir = dir.join("task");
        let node_dir = task_dir.join("n1");
        std::fs::create_dir_all(&node_dir).unwrap();
        let rejected = task_dir.join("rejected.jsonl");
        std::fs::write(
            &rejected,
            "{\"flag\":\"flag{guess-one}\",\"correct_flag_count\":0}\n\
             {\"flag\":\"flag{guess-two}\",\"correct_flag_count\":0}\n",
        )
        .unwrap();
        let notes = node_dir.join("NOTES.md");
        let node = Node::from_value(&serde_json::json!({"id":"n1","task":"solve Z"})).unwrap();

        let composed = child_task(&node, Some(&notes));
        assert!(composed.contains("[rejected candidates]"), "{composed}");
        assert!(composed.contains("flag{guess-two}"), "{composed}");
        assert!(composed.contains("do not submit or retry"), "{composed}");
        assert!(composed.ends_with("solve Z"), "{composed}");

        // A notes file in an unrelated tree gets no rejected block.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let plain = child_task(&node, Some(&other.join("n.md")));
        assert!(!plain.contains("[rejected candidates]"), "{plain}");

        // Custom name via the resolver; unsafe values fall back to the default.
        assert_eq!(
            rejected_file_name_from(Some(" DENIED.txt ")),
            "DENIED.txt".to_string()
        );
        assert_eq!(
            rejected_file_name_from(Some("../x")),
            DEFAULT_REJECTED_FILE.to_string()
        );
        assert_eq!(
            rejected_file_name_from(Some("")),
            DEFAULT_REJECTED_FILE.to_string()
        );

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
    fn failure_diagnosis_distinguishes_progress_from_empty_notes() {
        let dir = temp_notes_dir("failure-triage");
        let notes = dir.join("NOTES.md");
        let mut graph = Graph::from_nodes_value(&serde_json::json!([
            {"id": "n1", "task": "solve X", "notesFile": notes.to_string_lossy()}
        ]))
        .unwrap();
        let snapshot = graph.clone();
        let reason = "expected file was not produced: RESULT.md".to_string();

        apply_node_outcome(
            &mut graph,
            &snapshot,
            "n1",
            Ok("partial".to_string()),
            Err(reason.clone()),
            None,
        );
        let text = graph.get("n1").unwrap().result.as_deref().unwrap();
        assert!(text.contains("[failed-no-progress"), "{text}");
        assert!(text.contains(&reason), "{text}");
        assert_eq!(graph.get("n1").unwrap().status, Status::Failed);

        std::fs::write(&notes, "x".repeat(PROGRESS_NOTES_MIN_BYTES as usize)).unwrap();
        apply_node_outcome(
            &mut graph,
            &snapshot,
            "n1",
            Ok("partial".to_string()),
            Err(reason),
            None,
        );
        let text = graph.get("n1").unwrap().result.as_deref().unwrap();
        assert!(text.contains("[failed-with-progress"), "{text}");
        assert_eq!(graph.get("n1").unwrap().status, Status::Failed);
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
        assert!(std::fs::read_to_string(&notes)
            .unwrap()
            .ends_with(tail.trim_start_matches('…')));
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
                            (
                                id.clone(),
                                Err("expected file was not produced: FLAGS.txt".into()),
                            )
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
        assert!(
            result.contains("expected file was not produced"),
            "{result}"
        );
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

    fn set_nodes(registration: &Registration, nodes: Value) {
        let control = Control::default();
        let progress = std::sync::mpsc::channel().0;
        let set = serde_json::json!({"action": "set", "nodes": nodes});
        crate::plan::plan(registration, &set, &control, &progress).unwrap();
    }

    #[test]
    fn wait_secs_returns_partial_results_and_a_later_call_finishes_the_wave() {
        let registration = Registration::default();
        let control = Control::default();
        let progress = std::sync::mpsc::channel().0;
        set_nodes(
            &registration,
            serde_json::json!([{"id":"a","task":"a"},{"id":"b","task":"b"}]),
        );
        let params = serde_json::json!({"maxParallel": 2});
        let launch: &ChildLauncher = &|launch: Launch| {
            let id = launch.id.clone();
            std::thread::spawn(move || {
                let delay = if id == "a" { 60 } else { 1_800 };
                std::thread::sleep(Duration::from_millis(delay));
                ChildOutcome::Ran(Ok(format!("done {id}")))
            })
        };

        let first =
            dispatch_wave(&registration, &params, &control, &progress, Some(0), launch).unwrap();
        assert!(first.contains("0 settled, 2 still running"), "{first}");
        {
            let guard = lock_graph(&registration, &params);
            assert_eq!(guard.graph().get("a").unwrap().status, Status::Running);
            assert!(guard.wave().is_some());
        }

        let second =
            dispatch_wave(&registration, &params, &control, &progress, Some(1), launch).unwrap();
        assert!(
            second.contains("1 settled, 1 still running (b)"),
            "{second}"
        );
        {
            let guard = lock_graph(&registration, &params);
            let a = guard.graph().get("a").unwrap();
            assert_eq!(a.status, Status::Done);
            assert!(a.result.as_deref().unwrap().contains("done a"));
            assert_eq!(guard.graph().get("b").unwrap().status, Status::Running);
        }

        // No waitSecs: blocks until the remaining node settles and clears the job.
        let third =
            dispatch_wave(&registration, &params, &control, &progress, None, launch).unwrap();
        assert!(third.contains("dispatched 2 node(s)"), "{third}");
        let guard = lock_graph(&registration, &params);
        assert_eq!(guard.graph().get("b").unwrap().status, Status::Done);
        assert!(guard.wave().is_none());
    }

    #[test]
    fn freed_slot_goes_to_the_next_node_without_a_chunk_barrier() {
        let registration = Registration::default();
        let control = Control::default();
        let progress = std::sync::mpsc::channel().0;
        set_nodes(
            &registration,
            serde_json::json!([
                {"id":"a","task":"a"},{"id":"b","task":"b"},{"id":"c","task":"c"}
            ]),
        );
        let params = serde_json::json!({"maxParallel": 2});
        let launch: &ChildLauncher = &|launch: Launch| {
            let id = launch.id.clone();
            std::thread::spawn(move || {
                let delay = match id.as_str() {
                    "a" => 40,
                    "b" => 700,
                    _ => 500,
                };
                std::thread::sleep(Duration::from_millis(delay));
                ChildOutcome::Ran(Ok(format!("done {id}")))
            })
        };
        let started = Instant::now();
        let out = dispatch_wave(&registration, &params, &control, &progress, None, launch).unwrap();
        let elapsed = started.elapsed();
        assert!(out.contains("dispatched 3 node(s)"), "{out}");
        // Chunks of 2 would start `c` only after `b` (700ms) and finish ~1200ms;
        // a freed slot starts `c` at ~40ms, so the wave ends with `b` (~700ms).
        assert!(
            elapsed < Duration::from_millis(1000),
            "slot was not reused while b was still running: {elapsed:?}"
        );
        assert!(lock_graph(&registration, &params)
            .graph()
            .nodes
            .iter()
            .all(|node| node.status == Status::Done));
    }

    #[test]
    fn skipped_children_go_back_to_pending_and_do_not_count_as_a_wave() {
        let registration = Registration::default();
        let control = Control::default();
        let progress = std::sync::mpsc::channel().0;
        set_nodes(&registration, serde_json::json!([{"id":"a","task":"a"}]));
        let params = serde_json::json!({"maxParallel": 1});
        let launch: &ChildLauncher =
            &|_launch: Launch| std::thread::spawn(|| ChildOutcome::Skipped);
        let out = dispatch_wave(&registration, &params, &control, &progress, None, launch).unwrap();
        assert!(out.contains("dispatched 0 node(s)"), "{out}");
        let guard = lock_graph(&registration, &params);
        assert_eq!(guard.graph().get("a").unwrap().status, Status::Pending);
        assert_eq!(guard.graph().ready(), vec!["a".to_string()]);
        assert!(!guard.stall().stalled);
        assert!(guard.wave().is_none());
    }
}
