//! Model-facing metadata, shared by registration and contract tests.
use rpi_plugin_sdk::StableToolSchema;
use serde_json::{json, Value};

fn worker_properties() -> Value {
    let max_task_bytes =
        crate::graph::configured_task_byte_limit().unwrap_or(crate::graph::DEFAULT_MAX_TASK_BYTES);
    json!({
        "task": {"type":"string", "pattern":"\\S", "description":format!("Self-contained instructions: goal, exact workspace/files allowed, constraints, deliverables and acceptance checks. No parent conversation is copied. At most {max_task_bytes} UTF-8 bytes. Plan nodes trim before checking. Standalone subagent checks the original string.")},
        "role": {"type":"string", "description":"Role name. If agents/<role>.md (under $RPI_ORCHESTRATOR_AGENTS_DIR or $RPI_CODING_AGENT_DIR/agents) defines it, its tools list becomes the child --tools allowlist and its body is prepended to the task; otherwise it is only a label. Common definitions: recon, exploit, verify, worker. Standalone subagent default: worker."},
        "provider": {"type":"string", "description":"Usually omit both provider and model to inherit the parent session binding (best effort). An explicit nonblank provider disables inheritance of BOTH fields; specify a compatible model too when needed. Use only a known authenticated provider. Blank strings count as omitted."},
        "model": {"type":"string", "description":"Usually omit with provider. Any explicit nonblank model disables inheritance of BOTH fields; a model-only override is resolved by the child CLI, not paired with the parent provider. Prefer an explicit compatible provider/model pair. Missing host binding falls back to child defaults."},
        "maxTurns": {"type":"integer", "minimum":1, "maximum":64, "default":8, "description":"Hard child turn ceiling, 1..64; default 8. Real multi-step investigation/exploit nodes usually need 48-64; a node cut off at the cap only returns a failure plus its notes tail."},
        "timeoutSeconds": {"type":"integer", "minimum":10, "maximum":3600, "default":300, "description":"Child wall-clock budget in seconds, 10..3600; default 300. Each node verification gets a separate budget of this length. Hard nodes usually need 900-2400; a 64-turn node costs roughly 20-30s per turn."}
    })
}

fn nonblank_string() -> Value {
    json!({"type":"string", "pattern":"\\S"})
}

fn string_list() -> Value {
    json!({"type":"array", "items":nonblank_string()})
}

fn node_schema() -> Value {
    let mut properties = worker_properties();
    properties["id"] = json!({"type":"string", "pattern":"\\S", "description":"Unique node id; trimmed. Dependencies must name existing ids and form an acyclic graph."});
    properties["deps"] = json!({"type":"array", "items":nonblank_string(), "default":[], "description":"Prerequisite node ids; trimmed and deduplicated. All must be done before this node runs."});
    properties["expectFile"] = json!({"type":"string", "description":"Optional nonblank file path (trimmed), absolute or relative to the shared process cwd. After successful child exit the path must exist (directories also pass); existence only, not proof that this run created or changed it."});
    properties["verify"] = json!({"type":"string", "description":"Optional nonblank shell command (trimmed) run in shared cwd after child success and expectFile check. Must exit 0; use focused acceptance checks, not untrusted commands. Not a sandbox."});
    properties["notesFile"] = json!({"type":"string", "description":"Optional nonblank progress-notes path (trimmed, absolute or relative to cwd). Prefer a task-scoped file such as tsec/<code>/NOTES.md. Dispatch tells the child to append 1-3 line progress notes there, prepends existing notes when the file already has content (continuation after reset or from a sibling node), and returns the notes tail in the result when the node fails. Default when omitted: .rpi/orchestrator-notes/<id>.md under cwd."});
    json!({"type":"object", "properties":properties, "required":["id","task"], "additionalProperties":true})
}

fn parameters(name: &str) -> Value {
    match name {
        "subagent" => {
            json!({"type":"object", "properties":worker_properties(), "required":["task"], "additionalProperties":true})
        }
        "plan" => json!({
            "type":"object", "additionalProperties":true,
            "properties":{
                "action":{"type":"string", "enum":["set","update","show"], "default":"show"},
                "nodes":{"type":"array", "minItems":1, "items":node_schema(), "description":"action=set: pass an array of node objects directly, e.g. [{\"id\":\"n1\",\"task\":\"Run checks\"}]. Do not encode the array as a string. At least one node is required; there is no runtime node-count cap."},
                "addNodes":{"type":"array", "items":node_schema(), "description":"action=update: append new ids, before removals and dependency edits. Empty array is allowed."},
                "removeIds":{"type":"array", "items":nonblank_string(), "description":"action=update: remove ids (trimmed); unknown ids are ignored. Repair remaining dependencies in the same update."},
                "setDeps":{"type":"array", "items":{"type":"object", "properties":{"id":{"type":"string", "description":"Exact existing node id; unlike creation this field is NOT trimmed."}, "deps":string_list()}, "required":["id","deps"], "additionalProperties":true}, "description":"action=update: replace dependencies for existing ids; empty deps clears them. Dependency ids are trimmed and deduplicated."},
                "reset":{"type":"array", "items":nonblank_string(), "description":"action=update: re-arm existing ids to pending and clear their results. Also reset skipped dependents when retrying; this is not automatic."}
            },
            "allOf":[{"if":{"properties":{"action":{"const":"set"}},"required":["action"]},"then":{"required":["nodes"]}}]
        }),
        "dispatch" => {
            json!({"type":"object", "additionalProperties":true, "properties":{
                "maxParallel":{"type":"integer", "minimum":1, "maximum":16, "default":4, "description":"Concurrent children within this wave, 1..16; default 4. All nodes ready at wave start are started, queued behind at most maxParallel slots and given a slot as soon as one frees."},
                "waitSecs":{"type":"integer", "minimum":0, "maximum":600, "description":"Bounded wait for this call, 0..600 seconds. With it dispatch returns after at most that many seconds with the nodes finished so far while the rest keep running in the background; each finished node is verified and written to the graph immediately and its slot is reused at once. Omit it to block until the whole wave finishes; a later call while a wave is in flight continues waiting for its remainder. Use the time between polls for other tools (release resources, read state, prepare the next task)."},
                "acknowledgeStall":{"type":"boolean", "default":false, "description":"Set true to clear a stall pause (after consecutive waves with no newly-done node) and run the next wave. Revise the plan first; plan(action=set) also clears the pause."}
            }})
        }
        _ => unreachable!("unknown orchestrator tool"),
    }
}

pub(super) fn tool_schema(name: &str) -> StableToolSchema {
    let description = match name {
        "subagent" => "Run one bounded task in a fresh rpi subprocess, not the host-managed in-memory delegate_task. No parent conversation is copied; pass scope, file ownership, constraints and acceptance criteria in task. The child shares cwd/files/environment (no isolated worktree or sandbox), so avoid concurrent writes to the same files. Returns bounded output, not proof of task completion; inspect and verify it. Children cannot call subagent/plan/dispatch. Prefer delegate_task for host-managed delegation on the current execution binding, or plan + dispatch for dependency scheduling.",
        "plan" => "Author the session-scoped in-memory execution DAG, NOT plan_mode's read-only design/approval workflow. set replaces nodes; update applies addNodes, removeIds, setDeps, reset in that order and validates atomically; show (default) inspects. Only edit between dispatch waves. Nodes need self-contained tasks and non-overlapping write ownership in the shared workspace. Declare expectFile/verify acceptance checks: only dispatch can mark completion, and exit 0 alone can include a turn-limited incomplete answer. Session switches clear this graph; it is not a durable queue.",
        "dispatch" => "Execute one ready wave of the current plan using bounded rpi child processes. Call plan(set) first. All pending nodes whose dependencies are done at wave start are started; at most maxParallel run at once and a freed slot goes to the next queued node immediately. Pass waitSecs (0..600) for a bounded wait: the call returns with the nodes finished so far while the rest keep running in the background, so you can release resources or inspect state between polls and call dispatch again to collect the remainder; omit waitSecs to block until the whole wave finishes. Overlapping dispatch/edit calls are rejected. Inspect results and acceptance checks before the next wave; failed dependencies cause skipped nodes, and retries require explicit plan(update, reset). A failed node's summary includes the tail of its notesFile (or default per-node notes), so read it before retrying: resetting the node and dispatching again prepends those notes to the new child's task as continuation context. After consecutive waves with no newly-done node the wave is paused (STALLED notice): revise the plan then call again with acknowledgeStall=true, or replace the plan with plan(action=set). Shared files are not isolated: parallelize only independent work. Returns bounded per-node summaries and the updated graph.",
        _ => unreachable!("unknown orchestrator tool"),
    };
    crate::kit::schema(name, description, &parameters(name).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{configured_task_byte_limit, Graph, Node};

    fn registered(name: &str) -> Value {
        let schema = tool_schema(name);
        assert_eq!(rpi_plugin_sdk::stb_text!(schema.name), name);
        assert!(!rpi_plugin_sdk::stb_text!(schema.description).is_empty());
        serde_json::from_str(&rpi_plugin_sdk::stb_text!(schema.parameters)).unwrap()
    }

    #[test]
    fn registered_schemas_are_json_and_allow_host_context() {
        for name in ["subagent", "plan", "dispatch"] {
            let schema = registered(name);
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["additionalProperties"], true); // includes __rpi
            assert!(schema["properties"].is_object());
        }
        assert_eq!(registered("subagent")["required"], json!(["task"]));
        let parallel = &registered("dispatch")["properties"]["maxParallel"];
        assert_eq!(
            (
                parallel["minimum"].as_u64(),
                parallel["maximum"].as_u64(),
                parallel["default"].as_u64()
            ),
            (Some(1), Some(16), Some(4))
        );
        let wait = &registered("dispatch")["properties"]["waitSecs"];
        assert_eq!(
            (wait["minimum"].as_u64(), wait["maximum"].as_u64()),
            (Some(0), Some(600))
        );
    }

    #[test]
    fn plan_nested_items_and_conditional_requirement_match_parser() {
        let schema = registered("plan");
        let props = &schema["properties"];
        assert_eq!(props["nodes"]["minItems"], 1);
        assert_eq!(props["nodes"]["items"], props["addNodes"]["items"]);
        assert_eq!(props["nodes"]["items"]["required"], json!(["id", "task"]));
        let edit = &props["setDeps"]["items"];
        assert_eq!(edit["required"], json!(["id", "deps"]));
        assert_eq!(edit["properties"]["deps"]["items"]["type"], "string");
        assert_eq!(schema["allOf"][0]["then"]["required"], json!(["nodes"]));
        assert_eq!(props["action"]["default"], "show");
        assert!(Graph::from_nodes_value(&json!([])).is_err());
        assert!(Node::from_value(&json!({"id":"a"})).is_err());
        assert!(
            Graph::from_nodes_value(&json!([{"id":"a","task":"x","deps":["missing"]}])).is_err()
        );
    }

    #[test]
    fn node_schema_exposes_notes_file_and_raised_turn_cap() {
        let schema = registered("plan");
        let item = &schema["properties"]["nodes"]["items"]["properties"];
        assert_eq!(item["maxTurns"]["maximum"], 64);
        assert_eq!(item["maxTurns"]["default"], 8);
        assert_eq!(item["timeoutSeconds"]["maximum"], 3600);
        let notes = item["notesFile"]["description"].as_str().unwrap();
        assert!(notes.contains("prepends existing notes"), "{notes}");
        assert!(notes.contains("notes tail"), "{notes}");
    }

    #[test]
    fn node_defaults_bounds_and_utf8_rules_match_registered_metadata() {
        let schema = registered("plan");
        let fields = &schema["properties"]["nodes"]["items"]["properties"];
        let node = Node::from_value(&json!({"id":" a ","task":" x ","deps":["b"," b "]})).unwrap();
        assert_eq!(node.id, "a");
        assert_eq!(node.task, "x");
        assert_eq!(node.deps, vec!["b"]);
        assert_eq!(Some(node.max_turns), fields["maxTurns"]["default"].as_u64());
        assert_eq!(
            Some(node.timeout_secs),
            fields["timeoutSeconds"]["default"].as_u64()
        );
        let clamped =
            Node::from_value(&json!({"id":"a","task":"x","maxTurns":99,"timeoutSeconds":0}))
                .unwrap();
        assert_eq!(
            Some(clamped.max_turns),
            fields["maxTurns"]["maximum"].as_u64()
        );
        assert_eq!(
            Some(clamped.timeout_secs),
            fields["timeoutSeconds"]["minimum"].as_u64()
        );
        let limit = configured_task_byte_limit().unwrap();
        assert!(fields["task"]["description"]
            .as_str()
            .unwrap()
            .contains(&format!("{limit} UTF-8 bytes")));
        let task = format!("{}{}", "界".repeat(limit / 3), "x".repeat(limit % 3));
        let node = Node::from_value(&json!({"id":"a","task":format!(" {task} ")})).unwrap();
        assert_eq!(node.task, task);
        assert!(Node::from_value(&json!({"id":"a","task":format!("{task}x")})).is_err());
    }
}
