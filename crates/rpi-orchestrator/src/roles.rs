//! Role definitions for CTF subagents (`agents/*.md`).
//!
//! SDD §5.4: each role is a Markdown file with a small YAML-ish frontmatter
//! declaring `name`, `description` and `tools`, followed by the role prompt.
//! When a `plan` node (or a standalone `subagent` call) names a `role` that
//! matches a definition, dispatch:
//!
//! - restricts the child's tool allowlist with `--tools <a,b,c>` (in addition to
//!   the always-on `--exclude-tools` recursion guard), and
//! - prepends the role prompt to the task fed to the child on stdin.
//!
//! A role with no matching definition stays a pure label (upstream behaviour),
//! so existing plans keep working without an agents directory.
//!
//! Definition lookup order: `$RPI_ORCHESTRATOR_AGENTS_DIR`, then
//! `$RPI_CODING_AGENT_DIR/agents`, then `~/.rpi/agent/agents`.

use std::path::{Path, PathBuf};

/// Overrides the agents directory (highest precedence).
pub const AGENTS_DIR_ENV: &str = "RPI_ORCHESTRATOR_AGENTS_DIR";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoleDef {
    pub name: String,
    pub description: Option<String>,
    /// Tool allowlist. Empty means "no restriction".
    pub tools: Vec<String>,
    /// Role instructions prepended to the node task. May be empty.
    pub prompt: String,
}

/// What dispatch should hand to the child process after role resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedRole {
    /// Task text to write to the child's stdin.
    pub task: String,
    /// Comma-joined `--tools` allowlist, or `None` when unrestricted.
    pub tools: Option<String>,
}

/// Resolve a role against the ambient agents directory.
pub(crate) fn resolve(role: Option<&str>, task: &str) -> ResolvedRole {
    let dir = agents_dir();
    resolve_in_dir(dir.as_deref(), role, task)
}

/// Testable core: `dir == None` behaves like "no definitions available".
pub(crate) fn resolve_in_dir(dir: Option<&Path>, role: Option<&str>, task: &str) -> ResolvedRole {
    let role = role.map(str::trim).filter(|name| !name.is_empty());
    let Some(def) = dir.and_then(|dir| role.and_then(|name| load_role_from_dir(dir, name))) else {
        return ResolvedRole {
            task: task.to_string(),
            tools: None,
        };
    };
    let tools = if def.tools.is_empty() {
        None
    } else {
        Some(def.tools.join(","))
    };
    let task = if def.prompt.trim().is_empty() {
        task.to_string()
    } else {
        format!(
            "[role: {}]\n{}\n\n---\n\n{task}",
            def.name,
            def.prompt.trim()
        )
    };
    ResolvedRole { task, tools }
}

/// Agents directory for this process, if any candidate exists.
pub(crate) fn agents_dir() -> Option<PathBuf> {
    if let Some(dir) = non_empty_env(AGENTS_DIR_ENV) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = non_empty_env("RPI_CODING_AGENT_DIR") {
        return Some(PathBuf::from(dir).join("agents"));
    }
    let home = non_empty_env("HOME").or_else(|| non_empty_env("USERPROFILE"))?;
    Some(
        PathBuf::from(home)
            .join(".rpi")
            .join("agent")
            .join("agents"),
    )
}

fn non_empty_env(key: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(key).filter(|value| !value.is_empty())
}

/// Find the definition whose `name` (or file stem) equals `name`.
pub(crate) fn load_role_from_dir(dir: &Path, name: &str) -> Option<RoleDef> {
    // Fast path: `<name>.md` exists.
    let direct = dir.join(format!("{name}.md"));
    if let Ok(text) = std::fs::read_to_string(&direct) {
        if let Some(def) = parse_role_markdown(name, &text) {
            if def.name == name {
                return Some(def);
            }
        }
    }
    // Slow path: frontmatter `name` differs from the file stem.
    let entries = std::fs::read_dir(dir).ok()?;
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
        .collect();
    paths.sort();
    for path in paths {
        if path == direct {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(def) = parse_role_markdown(stem, &text) {
            if def.name == name {
                return Some(def);
            }
        }
    }
    None
}

/// Parse a role Markdown file. Returns `None` when there is no frontmatter.
pub(crate) fn parse_role_markdown(stem: &str, text: &str) -> Option<RoleDef> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut front = Vec::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if line.trim() == "---" {
            closed = true;
            break;
        }
        front.push(line);
    }
    if !closed {
        return None;
    }
    let body: String = lines.collect::<Vec<_>>().join("\n");

    let mut name = stem.trim().to_string();
    let mut description = None;
    let mut tools = Vec::new();
    for line in front {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "name" => {
                let cleaned = value.trim_matches(['"', '\'']).trim();
                if !cleaned.is_empty() {
                    name = cleaned.to_string();
                }
            }
            "description" => {
                let cleaned = value.trim_matches(['"', '\'']).trim();
                if !cleaned.is_empty() {
                    description = Some(cleaned.to_string());
                }
            }
            "tools" => tools = parse_tools(value),
            _ => {}
        }
    }
    if name.is_empty() {
        return None;
    }
    Some(RoleDef {
        name,
        description,
        tools,
        prompt: body.trim().to_string(),
    })
}

/// Accept `read, bash`, `[read, bash]` or quoted variants; keep only plausible
/// tool-name tokens so a malformed definition cannot smuggle CLI flags.
fn parse_tools(value: &str) -> Vec<String> {
    let value = value.trim();
    let value = value
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(value);
    let mut tools: Vec<String> = Vec::new();
    for raw in value.split(',') {
        let token = raw.trim().trim_matches(['"', '\'']).trim();
        if token.is_empty() {
            continue;
        }
        if !token.starts_with('-')
            && token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            tools.push(token.to_string());
        }
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECON: &str = r#"---
name: recon
description: Reconnaissance and information gathering
tools: read, bash
---
You are a reconnaissance specialist. Stay read-only: never modify the target.
"#;

    fn temp_agents_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zerg-roles-{tag}-{}-{}",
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
    fn parses_frontmatter_tools_and_prompt() {
        let def = parse_role_markdown("recon", RECON).unwrap();
        assert_eq!(def.name, "recon");
        assert_eq!(def.tools, vec!["read", "bash"]);
        assert!(def
            .prompt
            .starts_with("You are a reconnaissance specialist"));
        assert_eq!(
            def.description.as_deref(),
            Some("Reconnaissance and information gathering")
        );
    }

    #[test]
    fn parses_inline_list_and_drops_unsafe_tokens() {
        assert_eq!(
            parse_tools("[read, bash, edit]"),
            vec!["read", "bash", "edit"]
        );
        assert_eq!(
            parse_tools("read, --dangerously-skip, bash"),
            vec!["read", "bash"]
        );
        assert!(parse_tools("").is_empty());
    }

    #[test]
    fn missing_or_unclosed_frontmatter_is_ignored() {
        assert!(parse_role_markdown("x", "just a prompt").is_none());
        assert!(parse_role_markdown("x", "---\nname: x\n").is_none());
    }

    #[test]
    fn resolves_tools_and_prepends_prompt_for_known_role() {
        let dir = temp_agents_dir("known");
        std::fs::write(dir.join("recon.md"), RECON).unwrap();
        let resolved = resolve_in_dir(Some(&dir), Some("recon"), "scan 10.0.0.5");
        assert_eq!(resolved.tools.as_deref(), Some("read,bash"));
        assert!(resolved.task.starts_with("[role: recon]\n"));
        assert!(resolved.task.ends_with("---\n\nscan 10.0.0.5"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_role_or_missing_dir_stays_a_label() {
        let dir = temp_agents_dir("unknown");
        let resolved = resolve_in_dir(Some(&dir), Some("nope"), "do work");
        assert_eq!(resolved.task, "do work");
        assert!(resolved.tools.is_none());
        let none = resolve_in_dir(None, Some("recon"), "do work");
        assert_eq!(none.task, "do work");
        assert!(none.tools.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn frontmatter_name_can_differ_from_file_stem() {
        let dir = temp_agents_dir("renamed");
        std::fs::write(dir.join("01-recon.md"), RECON).unwrap();
        let def = load_role_from_dir(&dir, "recon").unwrap();
        assert_eq!(def.name, "recon");
        assert_eq!(def.tools, vec!["read", "bash"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
