#![forbid(unsafe_code)]

//! `rpi-orchestrator` — DAG subagent orchestration for the rpi Rust agent.
//!
//! A subagent is a child `rpi` process. Three tools share one session-scoped
//! task graph:
//!
//! - `subagent` — run one bounded task (the delegation primitive),
//! - `plan`     — author/edit the DAG,
//! - `dispatch` — run the ready set (one wave per call).
//!
//! The graph lives in this process's memory for the life of a run. Switching
//! sessions clears it — a human decides whether to resume or start over, rather
//! than the extension silently replaying an old branch. `plan`/`dispatch`
//! results still carry the graph in `details` for inspection. Design and
//! stages: `DESIGN.md`.

mod control;
mod dispatch;
mod graph;
mod host;
mod kit;
mod lifecycle;
mod plan;
mod roles;
mod runtime;
mod spawn;
mod stall;
mod state;
mod subagent;
mod tool_schema;
mod trace;

use runtime::Registration;
use serde_json::Value;
use std::sync::MutexGuard;

/// The orchestration graph owned by one registration.
///
/// The plan is session state: switching sessions must not let session B see or
/// dispatch session A's plan. The host injects `__rpi.sessionId` into every
/// plugin tool call ([`rpi_plugin_sdk::HOST_CONTEXT_KEY`]), so the current
/// session is known without the model supplying it. Sessionless tool calls
/// still use the graph of their registration.
#[derive(Default)]
pub(crate) struct GraphState {
    session: Option<String>,
    graph: graph::Graph,
    generation: u64,
    /// Consecutive waves without a newly-done node (SDD §4.3 stall guard).
    stall: stall::StallState,
    /// In-flight job-backed wave (`dispatch(waitSecs=...)` polled across calls).
    wave: Option<dispatch::WaveJob>,
    /// Controller-owned compact state tree (empty until a run adopts it).
    world: Option<state::WorldTree>,
}

/// The session id the host attached to this tool call, if any.
pub(crate) fn session_of(params: &Value) -> Option<String> {
    params
        .get(rpi_plugin_sdk::HOST_CONTEXT_KEY)
        .and_then(|ctx| ctx.get("sessionId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Lock the graph belonging to `params`' session.
///
/// A session change **resets** the graph: whether to resume an old plan or start
/// over is a human decision, not something the extension should silently replay.
/// A poisoned lock is recovered rather than panicking, mirroring the SDK's
/// tool-handle convention.
pub(crate) fn lock_graph<'a>(
    registration: &'a Registration,
    params: &Value,
) -> MutexGuard<'a, GraphState> {
    let session = session_of(params);
    let mut guard = registration.graph.lock().unwrap_or_else(|p| p.into_inner());
    if guard.session != session {
        // A wave that belonged to the previous session must not keep running.
        if let Some(job) = guard.take_wave() {
            job.cancel();
        }
        guard.session = session;
        guard.graph = graph::Graph::default();
        guard.world = None;
        guard.advance_generation();
    }
    guard
}

/// Rejoin a wave without changing the active session or touching a newer plan.
/// The generation also detects A -> B -> A switches with reused node ids.
pub(crate) fn lock_graph_for_wave<'a>(
    registration: &'a Registration,
    params: &Value,
    generation: u64,
) -> Result<MutexGuard<'a, GraphState>, String> {
    let guard = registration.graph.lock().unwrap_or_else(|p| p.into_inner());
    if guard.session != session_of(params) || guard.generation != generation {
        return Err(
            "plan or session changed while dispatch was running; stale results discarded".into(),
        );
    }
    Ok(guard)
}

impl GraphState {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn advance_generation(&mut self) {
        self.generation = self
            .generation
            .checked_add(1)
            .expect("graph generation exhausted");
    }

    pub(crate) fn is_running(&self) -> bool {
        self.graph
            .nodes
            .iter()
            .any(|node| node.status == graph::Status::Running)
    }

    pub(crate) fn graph(&self) -> &graph::Graph {
        &self.graph
    }

    pub(crate) fn graph_mut(&mut self) -> &mut graph::Graph {
        &mut self.graph
    }

    pub(crate) fn stall(&self) -> &stall::StallState {
        &self.stall
    }

    pub(crate) fn stall_mut(&mut self) -> &mut stall::StallState {
        &mut self.stall
    }

    pub(crate) fn wave(&self) -> Option<&dispatch::WaveJob> {
        self.wave.as_ref()
    }

    pub(crate) fn wave_mut(&mut self) -> Option<&mut dispatch::WaveJob> {
        self.wave.as_mut()
    }

    pub(crate) fn set_wave(&mut self, job: dispatch::WaveJob) {
        self.wave = Some(job);
    }

    pub(crate) fn take_wave(&mut self) -> Option<dispatch::WaveJob> {
        self.wave.take()
    }

    pub(crate) fn world(&self) -> Option<&state::WorldTree> {
        self.world.as_ref()
    }

    pub(crate) fn world_mut(&mut self) -> &mut Option<state::WorldTree> {
        &mut self.world
    }
}

/// Optional override for the orchestration guidance injected into the system
/// prompt. Guidance is **on by default whenever a goal is active** — `/goal`
/// implies orchestration, so no variable is needed. This only forces the decision:
/// `0/false/no/off` disables it even with a goal, `1/true/yes/on` enables it even
/// without one. When the host reports a tool inventory, the guide also
/// requires both `plan` and `dispatch` regardless of this override.
pub const GUIDE_ENV: &str = "RPI_ORCHESTRATOR_GUIDE";

/// Project-relative path of `rpi-goal`'s state. An active goal there is what turns
/// the guidance on — a deliberate coupling to `/goal` mode.
const GOALS_FILE: &str = ".rpi/goals.json";

const GUIDE_HEADING: &str = "## Subagent orchestration";

const GUIDE_SECTION: &str = r#"## Subagent orchestration

For work that has several steps, or steps that can run in parallel, use the
`plan` and `dispatch` tools instead of doing everything inline:

1. `plan` with action=set: write the task graph as nodes, each with an `id`, a
   self-contained `task`, and its `deps`.
2. `dispatch`: run the current ready wave. Nodes whose dependencies are done run
   in parallel (up to `maxParallel`).
3. Read the results, then `plan` with action=update (add/remove/re-dep/reset
   nodes) and `dispatch` again until the goal is met.

A subagent starts fresh and cannot see this conversation, so each node's `task`
must contain everything it needs. Prefer this over hand-rolling the whole
workflow with `bash`.

Concurrency and node budgets (plan/dispatch ONLY — unrelated to the `goal` tool;
never pass maxTurns/maxMinutes/tokenBudget to `goal(action=start)`):
- Run 6-8 nodes in flight (`maxParallel` 6-8, capped by CPU cores), and poll with
  `dispatch(waitSecs=60)`: each finished node is verified and committed to the
  graph at once and its slot is reused, while the main loop keeps the ability
  to re-check state and release finished resources between polls. Match the
  count to what can actually be used rather than the node limit: jobs that
  share mutable state (one target, one repo, one service) get one writer at a
  time, while read-only, analysis, or local/offline jobs fill the remaining
  slots. Keep CPU-heavy jobs (scans, brute force, decompilers) to about 2 at a
  time; beyond roughly one node per core more slots add contention, not
  throughput.
- `dispatch` accepts `waitSecs` (0-600). With it the call returns after at most
  that many seconds with the nodes finished so far while the rest keep running
  in the background; each finished node is verified and written to the graph as
  it ends and its slot is reused at once. Use the time between polls for other
  work — release finished resources, read state, prepare the next task — then
  call `dispatch` again (with `waitSecs`, or without it to wait for the whole
  wave) until every node is settled. Do not spin: poll at most every 30-60s.
- Two-phase node budget (mandatory): first send a scout node with `maxTurns`
  8-12 and `timeoutSeconds` 180-300; only after it confirms a concrete lead
  open a focused exploit node. Size the exploit node by task complexity:
  lower-complexity `maxTurns` 36-40 / `timeoutSeconds` 420-480, higher-complexity
  `maxTurns` 48-56 / `timeoutSeconds` 750-850 (cap 3600). Do not skip the scout
  phase or launch long-budget exploit nodes on speculative hypotheses; a failed
  retry keeps or lowers the budget (existing notes are prepended), never inflates
  it. Never let a stalled scout occupy a slot for 15 minutes.
- Stall recovery: when `dispatch` returns `STALLED` (consecutive waves with no
  new `done` node), do not acknowledge and relaunch the same tasks. Change the
  hypothesis, lower the budget, or switch to a different task, then revise the
  plan with `plan(action=update/set)` and dispatch again. Do not abandon
  orchestration to run a long sequence of blocking `bash` calls yourself.
- Set `role` to match each node's job (`recon`, `exploit`, `verify`, `worker`
  when those definitions exist): the role prompt is prepended and its tool
  allowlist narrows the child.

Shell and tool discipline (a few long calls dominate wall time):
- Each blocking bash call has a hard wall-time cap (default 60s, hard cap 90s
  even if you pass a larger `timeout`). Keep blocking commands under ~60s:
  never chain several target setups/downloads/teardowns into one call.
- Run slow jobs in the background (`cmd > log 2>&1 &`) and check them with one
  bounded command; do not block inside `sleep` polling loops.
- Prove a scan or brute force on one target first, then widen; write partial
  results to a file so a timeout loses nothing.
- Do not combine writing a large script and running it in one blocking call;
  write the file, then run it as a separate short call.

Progress notes and continuation:
- Set `notesFile` on every node, preferably a task-scoped file such as a
  per-task `NOTES.md`; when omitted it defaults to
  `.rpi/orchestrator-notes/<id>.md`. The child is told to append 1-3 line
  progress notes after each step.
- A failed node's result includes the tail of its notes file — read it before
  deciding. The child task states its turn budget and asks for a short result
  file next to its notes (`RPI_ORCHESTRATOR_RESULT_FILE` renames the default
  `RESULT.md`); `dispatch` returns that file automatically, so a node whose
  stdout is empty still reports its conclusion and next hypotheses. A child is
  told to write an initial version at about 60% of its turn budget (or before
  any long command), update it at about 80% and again before finishing; a
  missing file fails acceptance even when notes contain progress. To continue
  work that was cut off, `plan` with action=update and
  `reset` that node (keep or lower `maxTurns`, do not inflate a failing budget),
  then `dispatch` again:
  existing notes and the previous result are prepended to the retried task, so
  the retry resumes instead of starting over.
- Rejected candidates: if a `rejected.jsonl` (name configurable via
  `RPI_ORCHESTRATOR_REJECTED_FILE`) exists next to a node's notes directory or
  up to two levels above it, its tail is prepended to the child task as
  `[rejected candidates]`; have submissions append rejected candidates there
  so retries and sibling nodes do not resubmit them.

Pooled session protocol (active only when `zerg-ctl status` succeeds, meaning
the arbiter is enabled and listening; if it fails, e.g.
ZERG_CONTROLLER_ENABLE=0, ignore this section and work as a standalone
session):
- This run is one of several independent sessions sharing one arbiter. Do not
  choose tasks yourself: call `zerg-ctl claim <session>` first. A claim returns
  a task lease, `notes_dir`, `total_flags`, `target`/`brief` when provided, and
  `awaiting_begin: true` with `slot_budget: 0`.
- Read the task first: use `brief`/`target` and the materials in `notes_dir`,
  then state what the task is and the first concrete hypothesis:
  `zerg-ctl begin <session> <task> <lease> '<premise>' '<hypothesis>'`. Only
  `begin` releases `slot_budget` and returns the goal skeleton (`goal_title`,
  `goal_notes`). Do not start `plan`/`dispatch` before `begin` succeeds;
  retrying the same hypothesis on the same lease is idempotent, while a
  hypothesis already recorded for that task is rejected
  (`duplicate_hypothesis`) so a reopen must propose something new.
- On a begun lease: call `goal(action=start, title=<goal_title>,
  notes=<goal_notes>)`, then `plan(action=set)` and
  `dispatch(maxParallel=<slot_budget>, waitSecs=60)`. Keep every node's
  `notesFile` and result file inside the lease's `notes_dir`; never write to
  another session's lease or directory.
- Attach a fruit only for a judge/external-verifier confirmed result by calling
  `zerg-ctl complete <session> <task> <lease> [flag_ref]`. Wrong candidates go
  to a rejected list, never as fruits. When `complete=true`, call
  `goal_complete`, then `plan(action=replace)` to clear the graph and in-flight
  wave, then claim the next task and start a new goal. One goal per lease,
  always serial within a session.
- On timeout or stalemate: call `zerg-ctl release <session> <task> <lease>
  timeout`, then `goal_blocked`, then `plan(action=replace)` and claim the next
  task. `claim` can return `session_busy` with your existing lease after a
  restart: resume or release that lease before claiming anything new; if the
  busy response has `awaiting_begin: true`, call `begin` for that lease first.
- When all pending tasks are settled and time remains, `zerg-ctl scan <session>`
  reopens an unfruited branch; grow a new frontier with a different hypothesis
  (`zerg-ctl scan <session> <task> '<new hypothesis>'`).
- The arbiter alone holds global slots, online limits and the revisioned tree.
  Never write shared pool state directly from a session."#;

/// Tri-state read of [`GUIDE_ENV`]: `Some(true)` force on, `Some(false)` force
/// off, `None` means "decide from the goal state".
fn guide_override(value: Option<&str>) -> Option<bool> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "true" | "yes" | "on") => Some(true),
        Some("0" | "false" | "no" | "off") => Some(false),
        _ => None,
    }
}

/// Whether `rpi-goal` has an active goal in this project. Parsed leniently: any
/// read or parse problem simply means "no goal".
fn active_goal_from(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let Some(active) = value.get("active") else {
        return false;
    };
    !active.is_null() && active.get("status").and_then(Value::as_str) == Some("active")
}

fn active_goal_in_project(cwd: &std::path::Path) -> bool {
    match std::fs::read_to_string(cwd.join(GOALS_FILE)) {
        Ok(text) => active_goal_from(&text),
        Err(_) => false,
    }
}

// The guide describes a complete workflow. If the host can report its
// effective tools, both steps must be available in this session.
fn guide_tools_available(context: &Value) -> bool {
    context["tools"].as_array().is_none_or(|tools| {
        ["plan", "dispatch"]
            .iter()
            .all(|name| tools.iter().any(|tool| tool == *name))
    })
}

fn guide_enabled(registration: &Registration) -> bool {
    // Never inject into a subagent: it has no `plan`/`dispatch`, and telling it to
    // use them would just waste a turn.
    if std::env::var(crate::spawn::SUBAGENT_ENV).is_ok() {
        return false;
    }
    let preference = guide_override(std::env::var(GUIDE_ENV).ok().as_deref());
    if preference == Some(false) {
        return false;
    }
    let context = registration
        .host
        .as_ref()
        .and_then(host::Runtime::event_context)
        .unwrap_or(Value::Null);
    guide_tools_available(&context)
        && preference.unwrap_or_else(|| {
            let cwd = context["cwd"]
                .as_str()
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::current_dir().ok());
            cwd.as_deref().is_some_and(active_goal_in_project)
        })
}

fn write_out(out: &mut rpi_plugin_sdk::callbacks::Output<'_>, value: Value) {
    if out.is_available() {
        out.write(value.to_string());
    }
}

rpi_plugin_sdk::string_handler! {
/// Append the orchestration guidance to the system prompt, only when opted in.
///
/// Replacement contract: the handler reads the base prompt from the event's
/// `systemPrompt` and writes `{"systemPrompt": "..."}` when it changed it, or
/// `{}` (no change) otherwise. A malformed envelope declines rather than
/// replacing the host's prompt with our section alone.
fn on_before_agent_start(event_json, out, owner) {
    if !runtime::callback(owner).as_deref().is_some_and(guide_enabled) {
        write_out(out, serde_json::json!({}));
        return 0;
    }
    let parsed: Value = match serde_json::from_str(event_json) {
        Ok(value) => value,
        Err(_) => {
            write_out(out, serde_json::json!({}));
            return 0;
        }
    };
    let base = parsed
        .get("systemPrompt")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if base.contains(GUIDE_HEADING) {
        write_out(out, serde_json::json!({}));
        return 0;
    }
    let next = format!("{base}\n\n{GUIDE_SECTION}");
    write_out(out, serde_json::json!({"systemPrompt": next}));
    0
}
}

fn register(api: &rpi_plugin_sdk::PluginApi, cleanup: Option<lifecycle::Register>) -> i32 {
    let Some(register_tool) = api.register_tool else {
        return 1;
    };
    let slot = match cleanup {
        Some(cleanup) => match runtime::install(api, cleanup) {
            Ok(slot) => slot,
            Err(rc) => return rc,
        },
        None => runtime::LEGACY_SLOT,
    };
    if let Some(register_prompt) = api.register_before_agent_start {
        let rc = register_prompt(
            on_before_agent_start,
            rpi_plugin_sdk::callbacks::free_string,
            runtime::callback_data(slot),
        );
        if rc != 0 {
            return rc;
        }
    }
    let callbacks = kit::callbacks_for(slot);
    for (name, execute) in ["subagent", "plan", "dispatch"]
        .into_iter()
        .zip(callbacks.executes)
    {
        let schema = crate::tool_schema::tool_schema(name);
        let rc = register_tool(
            &schema,
            execute,
            callbacks.poll,
            callbacks.cancel,
            callbacks.destroy,
            crate::kit::plugin_free_string,
        );
        if rc != 0 {
            return rc;
        }
    }
    if cleanup.is_none() {
        runtime::install_legacy(api);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    fn registration() -> &'static Registration {
        static REGISTRATION: OnceLock<Registration> = OnceLock::new();
        REGISTRATION.get_or_init(Registration::default)
    }

    #[test]
    fn guide_requires_both_workflow_tools_when_known() {
        for tools in [vec![], vec!["plan"], vec!["dispatch"], vec!["subagent"]] {
            assert!(!guide_tools_available(&serde_json::json!({"tools":tools})));
        }
        assert!(guide_tools_available(
            &serde_json::json!({"tools":["dispatch","plan"]})
        ));
        assert!(guide_tools_available(&Value::Null));
        assert!(guide_tools_available(
            &serde_json::json!({"cwd":"/project"})
        ));
    }

    #[test]
    fn guide_includes_pooled_session_protocol() {
        assert!(GUIDE_SECTION.contains("zerg-ctl claim <session>"));
        assert!(GUIDE_SECTION.contains("zerg-ctl begin"));
        assert!(GUIDE_SECTION.contains("zerg-ctl complete"));
        assert!(GUIDE_SECTION.contains("zerg-ctl release"));
        assert!(GUIDE_SECTION.contains("plan(action=replace)"));
        assert!(GUIDE_SECTION.contains("ZERG_CONTROLLER_ENABLE=0"));
    }

    #[test]
    fn guide_env_override_is_tri_state() {
        for value in ["1", "true", "TRUE", "yes", "on", " on "] {
            assert_eq!(guide_override(Some(value)), Some(true), "{value}");
        }
        for value in ["0", "false", "no", "off", " OFF "] {
            assert_eq!(guide_override(Some(value)), Some(false), "{value}");
        }
        assert_eq!(guide_override(None), None);
        assert_eq!(guide_override(Some("")), None);
        assert_eq!(guide_override(Some("whatever")), None);
    }

    #[test]
    fn active_goal_is_detected_from_the_project_state() {
        assert!(active_goal_from(
            r#"{"active":{"status":"active"},"archived":[]}"#
        ));
        assert!(!active_goal_from(r#"{"active":null,"archived":[]}"#));
        assert!(!active_goal_from(r#"{"active":{"status":"paused"}}"#));
        assert!(!active_goal_from(r#"{"active":{"status":"complete"}}"#));
        assert!(!active_goal_from("{}"));
        assert!(!active_goal_from("not json"));
    }

    /// These tests reuse a fixture registration. A failed test still releases its lock.
    static GRAPH_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn graph_test_guard() -> MutexGuard<'static, ()> {
        GRAPH_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn params_for(session: Option<&str>) -> Value {
        match session {
            Some(id) => serde_json::json!({
                rpi_plugin_sdk::HOST_CONTEXT_KEY: { "sessionId": id }
            }),
            None => serde_json::json!({}),
        }
    }

    #[test]
    fn cancellation_before_the_first_chunk_keeps_the_whole_plan_retryable() {
        let _serial = graph_test_guard();
        let mut params = params_for(Some("cancel-before-first-chunk"));
        params["action"] = serde_json::json!("set");
        params["maxParallel"] = serde_json::json!(1);
        params["nodes"] = serde_json::json!([
            {"id":"a", "task":"a"},
            {"id":"b", "task":"b"},
            {"id":"dependent", "task":"dependent", "deps":["a"]}
        ]);
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        crate::plan::plan(registration(), &params, &control, &progress).unwrap();
        crate::dispatch::dispatch_with(
            registration(),
            &params,
            &control,
            &progress,
            |graph, ready, parallel, control, progress, parent, cwd| {
                // Cancel after dispatch marks the ready set running, but
                // before run_wave starts its first chunk. No child may run.
                control.cancel();
                crate::dispatch::run_wave(graph, ready, parallel, control, progress, parent, cwd)
            },
        )
        .unwrap();
        {
            let state = lock_graph(registration(), &params);
            for node in &state.graph().nodes {
                assert_eq!(
                    node.status,
                    graph::Status::Pending,
                    "unstarted node {} became {:?}",
                    node.id,
                    node.status
                );
            }
        }
        let control = crate::control::Control::default();
        let fixture = |_: &graph::Graph,
                       ready: &[String],
                       _: usize,
                       _: &crate::control::Control,
                       _: &crate::kit::Progress,
                       _: &crate::host::Selection,
                       _: Option<&std::path::Path>| {
            ready
                .iter()
                .map(|id| (id.clone(), Ok("fixture success".into())))
                .collect()
        };
        // Retrying without resetting the graph completes the independent nodes,
        // then their dependent on the next wave. The fixture launches no child.
        crate::dispatch::dispatch_with(registration(), &params, &control, &progress, fixture)
            .unwrap();
        assert_eq!(
            lock_graph(registration(), &params).graph().ready(),
            vec!["dependent"]
        );
        crate::dispatch::dispatch_with(registration(), &params, &control, &progress, fixture)
            .unwrap();
        assert!(lock_graph(registration(), &params)
            .graph()
            .nodes
            .iter()
            .all(|node| node.status == graph::Status::Done));
    }

    #[test]
    fn verification_keeps_plan_readable_and_does_not_commit_into_a_new_session() {
        use std::time::{Duration, Instant};
        let _serial = graph_test_guard();
        let marker_name = format!(
            "rpi-verify-review-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let marker = std::env::current_dir().unwrap().join(&marker_name);
        #[cfg(windows)]
        let verify = format!("echo started>{marker_name} & ping -n 31 127.0.0.1 >nul");
        #[cfg(unix)]
        let verify = format!(
            "printf started > '{}'; sleep 30",
            marker.to_string_lossy().replace('\'', "'\\''")
        );
        let mut params = params_for(Some("verification-a"));
        params["action"] = serde_json::json!("set");
        params["nodes"] = serde_json::json!([{"id":"x", "task":"original", "verify":verify}]);
        let control = crate::control::Control::default();
        crate::plan::plan(
            registration(),
            &params,
            &control,
            &std::sync::mpsc::channel().0,
        )
        .unwrap();
        let wave_params = params.clone();
        let wave_control = control.clone();
        let wave = std::thread::spawn(move || {
            crate::dispatch::dispatch_with(
                registration(),
                &wave_params,
                &wave_control,
                &std::sync::mpsc::channel().0,
                |_, ready, _, _, _, _, _| {
                    ready
                        .iter()
                        .map(|id| (id.clone(), Ok("fixture result".into())))
                        .collect()
                },
            )
        });
        let setup_deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < setup_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let verification_started = marker.exists();
        let (tx, rx) = std::sync::mpsc::channel();
        let show_params = params_for(Some("verification-a"));
        let show = std::thread::spawn(move || {
            let _ = tx.send(crate::plan::plan(
                registration(),
                &show_params,
                &crate::control::Control::default(),
                &std::sync::mpsc::channel().0,
            ));
        });
        let readable = rx.recv_timeout(Duration::from_millis(500));
        let replacement = if matches!(&readable, Ok(Ok(_))) {
            let editing = crate::plan::plan(
                registration(),
                &params,
                &control,
                &std::sync::mpsc::channel().0,
            );
            let mut replacement = params_for(Some("verification-b"));
            replacement["action"] = serde_json::json!("set");
            replacement["nodes"] = serde_json::json!([{"id":"x", "task":"replacement"}]);
            let result = crate::plan::plan(
                registration(),
                &replacement,
                &control,
                &std::sync::mpsc::channel().0,
            );
            Some((editing, result, replacement))
        } else {
            None
        };
        // Clean up both workers before any assertion, including on old code
        // where the show worker is blocked behind the verification command.
        control.cancel();
        let wave_result = wave.join().unwrap();
        show.join().unwrap();
        let _ = std::fs::remove_file(marker);
        assert!(
            verification_started,
            "verification fixture did not start: {wave_result:?}"
        );
        assert!(
            matches!(&readable, Ok(Ok(_))),
            "plan show blocked during verification: {readable:?}"
        );
        let (editing, result, replacement) = replacement.unwrap();
        assert!(editing.unwrap_err().contains("dispatch is running"));
        result.unwrap();
        assert!(wave_result.unwrap_err().contains("stale results discarded"));
        let state = lock_graph(registration(), &replacement);
        assert_eq!(state.graph().get("x").unwrap().task, "replacement");
        assert_eq!(
            state.graph().get("x").unwrap().status,
            graph::Status::Pending
        );
    }

    #[test]
    fn running_wave_rejects_plan_edits_and_overlapping_dispatch() {
        let _serial = graph_test_guard();
        let params = params_for(Some("busy-wave"));
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        let mut set = params.clone();
        set["action"] = serde_json::json!("set");
        set["nodes"] = serde_json::json!([{"id":"x", "task":"original"}]);
        crate::plan::plan(registration(), &set, &control, &progress).unwrap();
        let generation = {
            let mut guard = lock_graph(registration(), &params);
            guard.graph_mut().get_mut("x").unwrap().status = graph::Status::Running;
            guard.generation()
        };

        let mut update = params.clone();
        update["action"] = serde_json::json!("update");
        update["reset"] = serde_json::json!(["x"]);
        for edit in [&set, &update] {
            assert!(crate::plan::plan(registration(), edit, &control, &progress)
                .unwrap_err()
                .contains("dispatch is running"));
        }
        assert!(
            crate::plan::plan(registration(), &params, &control, &progress)
                .unwrap()
                .contains("original")
        );
        assert!(
            crate::dispatch::dispatch(registration(), &params, &control, &progress)
                .unwrap_err()
                .contains("already running")
        );
        {
            let mut guard = lock_graph_for_wave(registration(), &params, generation).unwrap();
            assert_eq!(
                guard.graph().get("x").unwrap().status,
                graph::Status::Running
            );
            guard.graph_mut().get_mut("x").unwrap().status = graph::Status::Done;
        }
        crate::plan::plan(registration(), &update, &control, &progress).unwrap();
        assert_eq!(
            lock_graph(registration(), &params)
                .graph()
                .get("x")
                .unwrap()
                .status,
            graph::Status::Pending
        );
        assert!(lock_graph_for_wave(registration(), &params, generation).is_err());
    }

    #[test]
    fn stale_wave_cannot_reset_new_session_or_touch_reused_node_ids() {
        let _serial = graph_test_guard();
        let a = params_for(Some("wave-a"));
        let b = params_for(Some("wave-b"));
        let old_generation = lock_graph(registration(), &a).generation();
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        let mut replacement = b.clone();
        replacement["action"] = serde_json::json!("set");
        replacement["nodes"] = serde_json::json!([{"id":"x", "task":"replacement"}]);
        crate::plan::plan(registration(), &replacement, &control, &progress).unwrap();
        assert!(lock_graph_for_wave(registration(), &a, old_generation).is_err());
        {
            // Inspect directly: using lock_graph(registration(), &b) would hide an accidental
            // reset by a stale completion by switching the session back again.
            let guard = registration().graph.lock().unwrap();
            assert_eq!(guard.session, session_of(&b));
            assert_eq!(guard.graph().get("x").unwrap().task, "replacement");
            assert_eq!(
                guard.graph().get("x").unwrap().status,
                graph::Status::Pending
            );
        }
        // Returning to A still must not accept an old A wave's results.
        replacement[rpi_plugin_sdk::HOST_CONTEXT_KEY] = a[rpi_plugin_sdk::HOST_CONTEXT_KEY].clone();
        crate::plan::plan(registration(), &replacement, &control, &progress).unwrap();
        assert!(lock_graph_for_wave(registration(), &a, old_generation).is_err());
        assert_eq!(
            lock_graph(registration(), &a)
                .graph()
                .get("x")
                .unwrap()
                .status,
            graph::Status::Pending
        );
    }

    /// Regression: the graph used to be one process-global value, so session B
    /// saw (and could dispatch) session A's plan. Each session now owns its own
    /// graph, and a switch resets rather than replays.
    #[test]
    fn graphs_are_isolated_per_session() {
        let _serial = graph_test_guard();
        let a = params_for(Some("session-a"));
        let b = params_for(Some("session-b"));

        let result = crate::plan::plan(
            registration(),
            &serde_json::json!({
                "action": "set",
                "nodes": [{"id": "only-a", "task": "a-task"}],
                rpi_plugin_sdk::HOST_CONTEXT_KEY: { "sessionId": "session-a" }
            }),
            &crate::control::Control::default(),
            &std::sync::mpsc::channel().0,
        )
        .unwrap();
        assert!(result.contains("only-a"));

        {
            let guard = lock_graph(registration(), &a);
            assert_eq!(guard.graph().nodes.len(), 1);
            assert!(guard.graph().get("only-a").is_some());
        }
        // A different session must not inherit that plan.
        {
            let guard = lock_graph(registration(), &b);
            assert!(
                guard.graph().nodes.is_empty(),
                "session B saw session A's plan"
            );
        }
    }

    /// Switching back to the first session starts clean rather than replaying:
    /// resuming an old plan is the human's decision.
    #[test]
    fn returning_to_a_session_does_not_resurrect_the_old_plan() {
        let _serial = graph_test_guard();
        let a = params_for(Some("session-a"));
        let b = params_for(Some("session-b"));
        for params in [&a, &b] {
            let mut guard = lock_graph(registration(), params);
            *guard.graph_mut() = graph::Graph::default();
            guard.graph_mut().nodes.push(
                graph::Node::from_value(&serde_json::json!({"id": "x", "task": "t"})).unwrap(),
            );
        }
        // Touch B, then come back to A: A's graph is reset, not restored.
        drop(lock_graph(registration(), &b));
        let guard = lock_graph(registration(), &a);
        assert!(
            guard.graph().nodes.is_empty(),
            "a stale plan survived a session round-trip"
        );
    }

    // ---------------------------------------------------------------------
    // SDD §8 acceptance tests (AC-1, AC-2, AC-3, AC-5). AC-4 lives in
    // spawn.rs (`child_command_applies_role_tool_allowlist`).
    // ---------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn fixture_ok(
        _graph: &graph::Graph,
        ready: &[String],
        _parallel: usize,
        _control: &crate::control::Control,
        _progress: &crate::kit::Progress,
        _parent: &crate::host::Selection,
        _cwd: Option<&std::path::Path>,
    ) -> Vec<(String, Result<String, String>)> {
        ready
            .iter()
            .map(|id| (id.clone(), Ok(format!("fixture success {id}"))))
            .collect()
    }

    /// AC-1: chain a→b→c runs one node per wave, in dependency order.
    #[test]
    fn sdd_ac1_chain_runs_one_wave_per_node_in_order() {
        let _serial = graph_test_guard();
        let session = params_for(Some("sdd-ac1"));
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        let mut set = session.clone();
        set["action"] = serde_json::json!("set");
        set["nodes"] = serde_json::json!([
            {"id":"a","task":"step a"},
            {"id":"b","task":"step b","deps":["a"]},
            {"id":"c","task":"step c","deps":["b"]}
        ]);
        crate::plan::plan(registration(), &set, &control, &progress).unwrap();

        let waves = std::cell::RefCell::new(Vec::<Vec<String>>::new());
        for _ in 0..3 {
            crate::dispatch::dispatch_with(
                registration(),
                &session,
                &control,
                &progress,
                |graph, ready, parallel, control, progress, parent, cwd| {
                    waves.borrow_mut().push(ready.to_vec());
                    fixture_ok(graph, ready, parallel, control, progress, parent, cwd)
                },
            )
            .unwrap();
        }
        assert_eq!(
            waves.into_inner(),
            vec![
                vec!["a".to_string()],
                vec!["b".to_string()],
                vec!["c".to_string()]
            ]
        );
        assert!(lock_graph(registration(), &session)
            .graph()
            .nodes
            .iter()
            .all(|node| node.status == graph::Status::Done));
    }

    /// AC-2: a child that exits 0 without producing `expectFile` is `failed`,
    /// and its dependent is skipped — not recorded as done.
    #[test]
    fn sdd_ac2_exit_zero_without_expect_file_is_failed() {
        let _serial = graph_test_guard();
        let session = params_for(Some("sdd-ac2"));
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        let mut set = session.clone();
        set["action"] = serde_json::json!("set");
        set["nodes"] = serde_json::json!([
            {"id":"a","task":"claims success","expectFile":"zerg-ac2-missing-artifact.txt"},
            {"id":"b","task":"after a","deps":["a"]}
        ]);
        crate::plan::plan(registration(), &set, &control, &progress).unwrap();

        let result = crate::dispatch::dispatch_with(
            registration(),
            &session,
            &control,
            &progress,
            fixture_ok,
        )
        .unwrap();
        assert!(
            result.contains("expected file was not produced"),
            "{result}"
        );
        let state = lock_graph(registration(), &session);
        assert_eq!(
            state.graph().get("a").unwrap().status,
            graph::Status::Failed
        );
        assert_eq!(
            state.graph().get("b").unwrap().status,
            graph::Status::Skipped
        );
    }

    /// AC-3: ready set empty while pending nodes remain must report "no
    /// progress" instead of spinning.
    #[test]
    fn sdd_ac3_no_ready_node_with_pending_reports_no_progress() {
        let _serial = graph_test_guard();
        let session = params_for(Some("sdd-ac3"));
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        {
            let mut guard = lock_graph(registration(), &session);
            *guard.graph_mut() = graph::Graph::from_nodes_value(&serde_json::json!([
                {"id":"a","task":"x"},
                {"id":"b","task":"y","deps":["a"]}
            ]))
            .unwrap();
            // Simulate a graph whose failed dependency was not propagated
            // (e.g. incomplete recovery): `b` is pending but can never run.
            guard.graph_mut().get_mut("a").unwrap().status = graph::Status::Failed;
        }
        let error =
            crate::dispatch::dispatch(registration(), &session, &control, &progress).unwrap_err();
        assert!(error.contains("no progress"), "{error}");
        assert!(error.contains("b"), "{error}");
    }

    /// AC-5 (orchestrator half): consecutive no-new-done waves trip the stall
    /// guard, pause dispatch, and recover on plan edit or acknowledgement.
    #[test]
    fn sdd_ac5_stall_guard_pauses_and_recovers() {
        let _serial = graph_test_guard();
        let env_key = crate::stall::STALL_ENV;
        let previous = std::env::var(env_key).ok();
        std::env::set_var(env_key, "2");
        let session = params_for(Some("sdd-ac5"));
        let control = crate::control::Control::default();
        let progress = std::sync::mpsc::channel().0;
        let mut set = session.clone();
        set["action"] = serde_json::json!("set");
        set["nodes"] = serde_json::json!([
            {"id":"a","task":"always fails acceptance","verify":"exit 3"},
            {"id":"b","task":"dependent","deps":["a"]}
        ]);
        crate::plan::plan(registration(), &set, &control, &progress).unwrap();

        let first = crate::dispatch::dispatch_with(
            registration(),
            &session,
            &control,
            &progress,
            fixture_ok,
        )
        .unwrap();
        assert!(!first.contains("STALLED"), "{first}");

        let mut reset = session.clone();
        reset["action"] = serde_json::json!("update");
        reset["reset"] = serde_json::json!(["a", "b"]);
        crate::plan::plan(registration(), &reset, &control, &progress).unwrap();

        let second = crate::dispatch::dispatch_with(
            registration(),
            &session,
            &control,
            &progress,
            fixture_ok,
        )
        .unwrap();
        assert!(second.contains("STALLED"), "{second}");
        assert!(second.contains("acknowledgeStall=true"), "{second}");

        // Paused: dispatch refuses until the plan changes or is acknowledged.
        let paused =
            crate::dispatch::dispatch(registration(), &session, &control, &progress).unwrap_err();
        assert!(paused.contains("stalled"), "{paused}");

        // Acknowledging resumes: reset the failed node, then dispatch with
        // acknowledgeStall=true. The next wave fails again (streak restarts at 1).
        crate::plan::plan(registration(), &reset, &control, &progress).unwrap();
        let mut ack = session.clone();
        ack["acknowledgeStall"] = serde_json::json!(true);
        let third =
            crate::dispatch::dispatch_with(registration(), &ack, &control, &progress, fixture_ok)
                .unwrap();
        assert!(third.contains("dispatched 1 node(s)"), "{third}");
        assert!(!third.contains("STALLED"), "{third}");

        match previous {
            Some(value) => std::env::set_var(env_key, value),
            None => std::env::remove_var(env_key),
        }
    }

    /// A host without `__rpi` (or an ephemeral session with no id) still works:
    /// it can plan within its registration.
    #[test]
    fn missing_session_id_uses_its_registration_graph() {
        let _serial = graph_test_guard();
        let none = params_for(None);
        assert!(session_of(&none).is_none());
        {
            let mut guard = lock_graph(registration(), &none);
            *guard.graph_mut() = graph::Graph::from_nodes_value(&serde_json::json!([
                {"id": "fallback", "task": "t"}
            ]))
            .unwrap();
        }
        let guard = lock_graph(registration(), &params_for(None));
        assert!(guard.graph().get("fallback").is_some());
    }

    #[test]
    fn world_tree_is_isolated_per_session() {
        let _serial = graph_test_guard();
        let a = params_for(Some("tree-session-a"));
        {
            let mut guard = lock_graph(registration(), &a);
            *guard.world_mut() = Some(state::WorldTree::new_with_sessions(3));
            guard
                .world_mut()
                .as_mut()
                .unwrap()
                .grow_goal(0, "s1", "g1", "c01", 2, "l1")
                .unwrap();
        }
        assert_eq!(lock_graph(registration(), &a).world().unwrap().rev, 1);
        let b = params_for(Some("tree-session-b"));
        assert!(lock_graph(registration(), &b).world().is_none());
        assert!(lock_graph(registration(), &a).world().is_none());
    }
}
