//! Compact, revisioned state tree for multi-session tournament orchestration.
//!
//! `root -> session -> goal -> frontier / fruit` is a strict ownership tree;
//! evidence lives in an append-only `records.jsonl` and is referenced by
//! `rec_XXXXXX` strings. The tree never stores large text, which avoids the
//! context bloat of a growing shared graph and keeps verified claims anchored
//! to objective tool output. Only the Controller (main agent) mutates it.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const MAX_TITLE_BYTES: usize = 32;
pub const MAX_SUMMARY_BYTES: usize = 180;
pub const MAX_RECORD_REFS: usize = 8;
pub const MAX_NODES: usize = 512;
pub const CONTEXT_BYTES: usize = 1_200;
pub const RECORD_REF_PREFIX: &str = "rec_";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrontierStatus {
    Open,
    Exhausted,
    Resolved,
    Pruned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Active,
    Done,
    Timeout,
    Pruned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimStatus {
    Verified,
    Refuted,
    Hypothesis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    Medium,
    High,
}

/// Condition is always an object, never a string: prevents unconditional
/// conclusions where a 403 was collapsed into "route unreachable".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    #[serde(default)]
    pub principal: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub route: String,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub key: String,
    pub status: ClaimStatus,
    pub statement: String,
    pub condition: Condition,
    #[serde(default)]
    pub premise_keys: Vec<String>,
    #[serde(default)]
    pub record_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frontier {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub status: FrontierStatus,
    #[serde(default)]
    pub condition: Condition,
    #[serde(default)]
    pub premise_keys: Vec<String>,
    #[serde(default)]
    pub record_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fruit {
    pub key: String,
    pub flag_ref: String,
    #[serde(default)]
    pub record_refs: Vec<String>,
    #[serde(default)]
    pub claim_keys: Vec<String>,
    #[serde(default)]
    pub verified_at: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Goal {
    pub challenge: String,
    pub session: String,
    #[serde(default)]
    pub status: GoalStatus,
    #[serde(default)]
    pub total_flags: usize,
    #[serde(default)]
    pub token_cap: Option<u64>,
    #[serde(default)]
    pub elapsed_cap_s: Option<u64>,
    #[serde(default)]
    pub low_gain_streak: u32,
    #[serde(default)]
    pub lease_token: Option<String>,
    #[serde(default)]
    pub frontiers: Vec<Frontier>,
    #[serde(default)]
    pub fruits: Vec<Fruit>,
}

impl Default for GoalStatus {
    fn default() -> Self {
        GoalStatus::Active
    }
}

impl Default for FrontierStatus {
    fn default() -> Self {
        FrontierStatus::Open
    }
}

impl Default for Priority {
    fn default() -> Self {
        Priority::High
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionBranch {
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub goals: Vec<String>,
}

/// The single-rooted ownership tree. Serialized as one revisioned JSON document.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WorldTree {
    pub rev: u64,
    #[serde(default)]
    pub sessions: BTreeMap<String, SessionBranch>,
    #[serde(default)]
    pub goals: BTreeMap<String, Goal>,
    #[serde(default)]
    pub claims: BTreeMap<String, Claim>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeError {
    RevConflict {
        expected: u64,
        actual: u64,
    },
    UnknownSession(String),
    UnknownGoal(String),
    DuplicateGoal(String),
    DuplicateKey(String),
    DuplicateFlagRef(String),
    InvalidRecordRef(String),
    EmptyCondition(String),
    MissingEvidence(String),
    TextTooLong {
        field: &'static str,
        bytes: usize,
        limit: usize,
    },
    TooManyRefs {
        field: &'static str,
        count: usize,
    },
    NodeCapReached(usize),
    BrokenParent {
        goal: String,
        session: String,
    },
    InvalidJson(String),
}

impl fmt::Display for TreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TreeError::RevConflict { expected, actual } => {
                write!(f, "rev conflict: base={expected} current={actual}")
            }
            TreeError::UnknownSession(s) => write!(f, "unknown session: {s}"),
            TreeError::UnknownGoal(g) => write!(f, "unknown goal: {g}"),
            TreeError::DuplicateGoal(g) => write!(f, "duplicate goal: {g}"),
            TreeError::DuplicateKey(k) => write!(f, "duplicate key: {k}"),
            TreeError::DuplicateFlagRef(r) => write!(f, "duplicate flag_ref: {r}"),
            TreeError::InvalidRecordRef(r) => write!(f, "invalid record ref: {r}"),
            TreeError::EmptyCondition(k) => write!(f, "condition must be an object: {k}"),
            TreeError::MissingEvidence(k) => {
                write!(f, "verified/refuted requires record_refs: {k}")
            }
            TreeError::TextTooLong {
                field,
                bytes,
                limit,
            } => {
                write!(f, "{field} too long: {bytes}>{limit}")
            }
            TreeError::TooManyRefs { field, count } => {
                write!(f, "too many {field}: {count}>{MAX_RECORD_REFS}")
            }
            TreeError::NodeCapReached(n) => write!(f, "node cap reached: {n}>={MAX_NODES}"),
            TreeError::BrokenParent { goal, session } => {
                write!(f, "goal {goal} parent mismatch with session {session}")
            }
            TreeError::InvalidJson(e) => write!(f, "invalid tree json: {e}"),
        }
    }
}

impl std::error::Error for TreeError {}

fn valid_refs(refs: &[String]) -> bool {
    !refs.is_empty()
        && refs.len() <= MAX_RECORD_REFS
        && refs.iter().all(|r| {
            r.starts_with(RECORD_REF_PREFIX)
                && r[RECORD_REF_PREFIX.len()..]
                    .chars()
                    .all(|c| c.is_ascii_digit())
        })
}

fn condition_is_object(value: &serde_json::Value) -> bool {
    value.is_object()
}

impl WorldTree {
    pub fn new_with_sessions(n: usize) -> Self {
        let mut tree = WorldTree::default();
        for i in 1..=n {
            tree.sessions.insert(
                format!("s{i}"),
                SessionBranch {
                    active: true,
                    goals: Vec::new(),
                },
            );
        }
        tree
    }

    pub fn from_json(text: &str) -> Result<Self, TreeError> {
        let tree: WorldTree =
            serde_json::from_str(text).map_err(|e| TreeError::InvalidJson(e.to_string()))?;
        tree.validate()?;
        Ok(tree)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn node_count(&self) -> usize {
        1 + self.sessions.len()
            + self.goals.len()
            + self.claims.len()
            + self
                .goals
                .values()
                .map(|g| g.frontiers.len() + g.fruits.len())
                .sum::<usize>()
    }

    fn check_rev(&self, base_rev: u64) -> Result<(), TreeError> {
        if base_rev != self.rev {
            return Err(TreeError::RevConflict {
                expected: base_rev,
                actual: self.rev,
            });
        }
        if self.node_count() >= MAX_NODES {
            return Err(TreeError::NodeCapReached(self.node_count()));
        }
        Ok(())
    }

    pub fn grow_goal(
        &mut self,
        base_rev: u64,
        session: &str,
        goal_id: &str,
        challenge: &str,
        total_flags: usize,
        lease_token: &str,
    ) -> Result<(), TreeError> {
        self.check_rev(base_rev)?;
        let branch = self
            .sessions
            .get_mut(session)
            .ok_or_else(|| TreeError::UnknownSession(session.to_string()))?;
        if self.goals.contains_key(goal_id) {
            return Err(TreeError::DuplicateGoal(goal_id.to_string()));
        }
        branch.goals.push(goal_id.to_string());
        self.goals.insert(
            goal_id.to_string(),
            Goal {
                challenge: challenge.to_string(),
                session: session.to_string(),
                status: GoalStatus::Active,
                total_flags,
                lease_token: Some(lease_token.to_string()),
                ..Goal::default()
            },
        );
        self.rev += 1;
        Ok(())
    }

    pub fn grow_frontier(
        &mut self,
        base_rev: u64,
        goal_id: &str,
        frontier: Frontier,
    ) -> Result<(), TreeError> {
        self.check_rev(base_rev)?;
        let goal = self
            .goals
            .get_mut(goal_id)
            .ok_or_else(|| TreeError::UnknownGoal(goal_id.to_string()))?;
        if frontier.title.len() > MAX_TITLE_BYTES {
            return Err(TreeError::TextTooLong {
                field: "frontier.title",
                bytes: frontier.title.len(),
                limit: MAX_TITLE_BYTES,
            });
        }
        if frontier.summary.len() > MAX_SUMMARY_BYTES {
            return Err(TreeError::TextTooLong {
                field: "frontier.summary",
                bytes: frontier.summary.len(),
                limit: MAX_SUMMARY_BYTES,
            });
        }
        if goal.frontiers.iter().any(|f| f.key == frontier.key) {
            return Err(TreeError::DuplicateKey(frontier.key.clone()));
        }
        if !frontier.record_refs.is_empty() && !valid_refs(&frontier.record_refs) {
            return Err(TreeError::InvalidRecordRef(frontier.record_refs.join(",")));
        }
        goal.frontiers.push(frontier);
        self.rev += 1;
        Ok(())
    }

    pub fn record_claim(&mut self, base_rev: u64, claim: Claim) -> Result<(), TreeError> {
        self.check_rev(base_rev)?;
        if claim.statement.len() > MAX_SUMMARY_BYTES {
            return Err(TreeError::TextTooLong {
                field: "claim.statement",
                bytes: claim.statement.len(),
                limit: MAX_SUMMARY_BYTES,
            });
        }
        if matches!(claim.status, ClaimStatus::Verified | ClaimStatus::Refuted)
            && !valid_refs(&claim.record_refs)
        {
            return Err(TreeError::MissingEvidence(claim.key.clone()));
        }
        if self.claims.contains_key(&claim.key) {
            return Err(TreeError::DuplicateKey(claim.key.clone()));
        }
        self.claims.insert(claim.key.clone(), claim);
        self.rev += 1;
        Ok(())
    }

    /// Reject a malformed `condition` coming from a string field (the schema
    /// guard used by the champion Observer). Returns Ok(()) when it is an object.
    pub fn validate_condition_json(value: &serde_json::Value, key: &str) -> Result<(), TreeError> {
        if condition_is_object(value) {
            Ok(())
        } else {
            Err(TreeError::EmptyCondition(key.to_string()))
        }
    }

    /// Attach one judge-verified fruit. Returns `true` when the goal now has all
    /// its flags and should be archived.
    pub fn attach_fruit(
        &mut self,
        base_rev: u64,
        goal_id: &str,
        fruit: Fruit,
    ) -> Result<bool, TreeError> {
        self.check_rev(base_rev)?;
        if !valid_refs(&fruit.record_refs) || !fruit.flag_ref.starts_with(RECORD_REF_PREFIX) {
            return Err(TreeError::MissingEvidence(fruit.key.clone()));
        }
        let goal = self
            .goals
            .get_mut(goal_id)
            .ok_or_else(|| TreeError::UnknownGoal(goal_id.to_string()))?;
        if goal.status != GoalStatus::Active {
            return Err(TreeError::UnknownGoal(format!("{goal_id} is not active")));
        }
        if goal.fruits.iter().any(|f| f.flag_ref == fruit.flag_ref) {
            return Err(TreeError::DuplicateFlagRef(fruit.flag_ref.clone()));
        }
        goal.fruits.push(fruit);
        let complete = goal.fruits.len() >= goal.total_flags;
        if complete {
            goal.status = GoalStatus::Done;
            goal.lease_token = None;
        }
        self.rev += 1;
        Ok(complete)
    }

    pub fn prune(
        &mut self,
        base_rev: u64,
        goal_id: &str,
        status: GoalStatus,
    ) -> Result<(), TreeError> {
        self.check_rev(base_rev)?;
        let goal = self
            .goals
            .get_mut(goal_id)
            .ok_or_else(|| TreeError::UnknownGoal(goal_id.to_string()))?;
        goal.status = status;
        goal.lease_token = None;
        for f in &mut goal.frontiers {
            if f.status == FrontierStatus::Open {
                f.status = FrontierStatus::Pruned;
            }
        }
        self.rev += 1;
        Ok(())
    }

    /// Pruned goals with missing fruits, ranked by remaining fruit count then
    /// lower `low_gain_streak`. Used when time remains after all pending tasks.
    pub fn unfruited_candidates(&self) -> Vec<String> {
        let mut out: Vec<(usize, u32, String)> = self
            .goals
            .iter()
            .filter(|(_, g)| g.status == GoalStatus::Pruned && g.fruits.len() < g.total_flags)
            .map(|(id, g)| {
                (
                    g.total_flags.saturating_sub(g.fruits.len()),
                    g.low_gain_streak,
                    id.clone(),
                )
            })
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        out.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Choose the next unfruited branch to continue. Rejects goals with a
    /// refuted premise or an exhausted time/token budget.
    pub fn next_unfruited(&self, now_elapsed_s: u64, now_tokens: u64) -> Option<String> {
        let refuted: BTreeSet<&str> = self
            .claims
            .iter()
            .filter(|(_, c)| c.status == ClaimStatus::Refuted)
            .map(|(k, _)| k.as_str())
            .collect();
        self.unfruited_candidates().into_iter().find(|id| {
            let goal = &self.goals[id];
            if goal.lease_token.is_some() {
                return false;
            }
            // One active lease per challenge: never let two sessions write the same task.
            if self
                .goals
                .values()
                .any(|other| other.challenge == goal.challenge && other.lease_token.is_some())
            {
                return false;
            }
            if goal.elapsed_cap_s.map_or(false, |cap| now_elapsed_s >= cap) {
                return false;
            }
            if goal.token_cap.map_or(false, |cap| now_tokens >= cap) {
                return false;
            }
            // Only an open frontier whose premises survive can be resumed;
            // a pruned branch needs a new frontier (new hypothesis) first.
            goal.frontiers.iter().any(|f| {
                f.status == FrontierStatus::Open
                    && !f.premise_keys.iter().any(|k| refuted.contains(k.as_str()))
            })
        })
    }

    /// Bounded child-task context: current claim + top open frontier + refuted.
    pub fn compact_context(&self, goal_id: &str) -> String {
        let Some(goal) = self.goals.get(goal_id) else {
            return String::new();
        };
        let mut out = String::new();
        out.push_str(&format!("[world state] goal={}\n", goal.challenge));
        for (key, claim) in self
            .claims
            .iter()
            .filter(|(_, c)| c.status == ClaimStatus::Verified)
            .take(2)
        {
            out.push_str(&format!("verified {key}: {}\n", claim.statement));
        }
        if let Some(f) = goal
            .frontiers
            .iter()
            .filter(|f| f.status == FrontierStatus::Open)
            .max_by_key(|f| f.priority)
        {
            out.push_str(&format!("open frontier {}: {}\n", f.key, f.title));
        }
        for (key, claim) in self
            .claims
            .iter()
            .filter(|(_, c)| c.status == ClaimStatus::Refuted)
            .take(3)
        {
            out.push_str(&format!("refuted {key}: {}\n", claim.statement));
        }
        if out.len() > CONTEXT_BYTES {
            out.truncate(CONTEXT_BYTES);
        }
        out
    }

    pub fn validate(&self) -> Result<(), TreeError> {
        for (sid, branch) in &self.sessions {
            for gid in &branch.goals {
                let Some(goal) = self.goals.get(gid) else {
                    return Err(TreeError::UnknownGoal(gid.clone()));
                };
                if &goal.session != sid {
                    return Err(TreeError::BrokenParent {
                        goal: gid.clone(),
                        session: sid.clone(),
                    });
                }
            }
        }
        for (gid, goal) in &self.goals {
            if !self
                .sessions
                .get(&goal.session)
                .map_or(false, |b| b.goals.contains(gid))
            {
                return Err(TreeError::BrokenParent {
                    goal: gid.clone(),
                    session: goal.session.clone(),
                });
            }
            let mut flags = BTreeSet::new();
            for f in &goal.fruits {
                if !valid_refs(&f.record_refs) {
                    return Err(TreeError::MissingEvidence(f.key.clone()));
                }
                if !flags.insert(f.flag_ref.as_str()) {
                    return Err(TreeError::DuplicateFlagRef(f.flag_ref.clone()));
                }
            }
            if goal.fruits.len() > goal.total_flags {
                return Err(TreeError::DuplicateFlagRef(gid.clone()));
            }
            let mut keys = BTreeSet::new();
            for fr in &goal.frontiers {
                if fr.title.len() > MAX_TITLE_BYTES || fr.summary.len() > MAX_SUMMARY_BYTES {
                    return Err(TreeError::TextTooLong {
                        field: "frontier.text",
                        bytes: fr.title.len().max(fr.summary.len()),
                        limit: MAX_SUMMARY_BYTES,
                    });
                }
                if !fr.record_refs.is_empty() && !valid_refs(&fr.record_refs) {
                    return Err(TreeError::InvalidRecordRef(fr.record_refs.join(",")));
                }
                if !keys.insert(fr.key.as_str()) {
                    return Err(TreeError::DuplicateKey(fr.key.clone()));
                }
            }
        }
        for (key, claim) in &self.claims {
            if claim.statement.len() > MAX_SUMMARY_BYTES {
                return Err(TreeError::TextTooLong {
                    field: "claim.statement",
                    bytes: claim.statement.len(),
                    limit: MAX_SUMMARY_BYTES,
                });
            }
            if matches!(claim.status, ClaimStatus::Verified | ClaimStatus::Refuted)
                && !valid_refs(&claim.record_refs)
            {
                return Err(TreeError::MissingEvidence(key.clone()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_condition() -> Condition {
        Condition {
            principal: "user".into(),
            method: "POST".into(),
            route: "/login".into(),
            phase: "exploit".into(),
            ..Condition::default()
        }
    }

    fn sample_frontier(key: &str, title: &str) -> Frontier {
        Frontier {
            key: key.into(),
            title: title.into(),
            summary: String::new(),
            priority: Priority::High,
            status: FrontierStatus::Open,
            condition: sample_condition(),
            premise_keys: vec![],
            record_refs: vec!["rec_000001".into()],
        }
    }

    fn sample_fruit(key: &str, rec: &str) -> Fruit {
        Fruit {
            key: key.into(),
            flag_ref: rec.into(),
            record_refs: vec![rec.into()],
            claim_keys: vec![],
            verified_at: Some(1),
        }
    }

    #[test]
    fn grow_goal_enforces_rev_and_parent() {
        let mut t = WorldTree::new_with_sessions(3);
        assert_eq!(t.rev, 0);
        assert!(matches!(
            t.grow_goal(1, "s1", "g1", "c01", 1, "l1"),
            Err(TreeError::RevConflict {
                expected: 1,
                actual: 0
            })
        ));
        assert!(matches!(
            t.grow_goal(0, "sX", "g1", "c01", 1, "l1"),
            Err(TreeError::UnknownSession(_))
        ));
        t.grow_goal(0, "s1", "g1", "c01", 2, "l1").unwrap();
        assert_eq!(t.rev, 1);
        assert_eq!(t.goals["g1"].session, "s1");
        assert!(matches!(
            t.grow_goal(1, "s2", "g1", "c01", 1, "l2"),
            Err(TreeError::DuplicateGoal(_))
        ));
        t.validate().unwrap();
    }

    #[test]
    fn condition_must_be_object_and_verified_claim_needs_evidence() {
        assert!(WorldTree::validate_condition_json(&serde_json::json!("403"), "clm_403").is_err());
        assert!(WorldTree::validate_condition_json(
            &serde_json::json!({"method": "GET"}),
            "clm_403"
        )
        .is_ok());

        let mut t = WorldTree::new_with_sessions(1);
        let bad = Claim {
            key: "clm_bad".into(),
            status: ClaimStatus::Verified,
            statement: "admin bypass".into(),
            condition: sample_condition(),
            premise_keys: vec![],
            record_refs: vec![],
        };
        assert!(matches!(
            t.record_claim(0, bad.clone()),
            Err(TreeError::MissingEvidence(_))
        ));
        let good = Claim {
            record_refs: vec!["rec_000042".into()],
            ..bad
        };
        t.record_claim(0, good).unwrap();
        assert_eq!(t.rev, 1);
        t.validate().unwrap();
    }

    #[test]
    fn frontier_bounds_and_ref_format() {
        let mut t = WorldTree::new_with_sessions(1);
        t.grow_goal(0, "s1", "g1", "c01", 1, "l1").unwrap();
        let long = sample_frontier("fr_1", &"x".repeat(MAX_TITLE_BYTES + 1));
        assert!(matches!(
            t.grow_frontier(1, "g1", long),
            Err(TreeError::TextTooLong { .. })
        ));
        let bad_ref = Frontier {
            record_refs: vec!["notes.md".into()],
            ..sample_frontier("fr_1", "ok")
        };
        assert!(matches!(
            t.grow_frontier(1, "g1", bad_ref),
            Err(TreeError::InvalidRecordRef(_))
        ));
        assert_eq!(t.rev, 1);
        t.grow_frontier(1, "g1", sample_frontier("fr_1", "SQLi"))
            .unwrap();
        assert_eq!(t.rev, 2);
    }

    #[test]
    fn multiple_fruits_complete_goal_and_reject_duplicates() {
        let mut t = WorldTree::new_with_sessions(1);
        t.grow_goal(0, "s1", "g1", "c02", 3, "l1").unwrap();
        assert!(!t
            .attach_fruit(1, "g1", sample_fruit("f1", "rec_000001"))
            .unwrap());
        assert!(!t
            .attach_fruit(2, "g1", sample_fruit("f2", "rec_000002"))
            .unwrap());
        assert!(matches!(
            t.attach_fruit(3, "g1", sample_fruit("f3", "rec_000002")),
            Err(TreeError::DuplicateFlagRef(_))
        ));
        assert!(t
            .attach_fruit(3, "g1", sample_fruit("f3", "rec_000003"))
            .unwrap());
        assert_eq!(t.goals["g1"].status, GoalStatus::Done);
        assert!(t.goals["g1"].lease_token.is_none());
        t.validate().unwrap();
    }

    #[test]
    fn prune_and_unfruited_rescan() {
        let mut t = WorldTree::new_with_sessions(2);
        t.grow_goal(0, "s1", "g1", "c03", 2, "l1").unwrap();
        t.grow_frontier(1, "g1", sample_frontier("fr_1", "JWT"))
            .unwrap();
        t.attach_fruit(2, "g1", sample_fruit("f1", "rec_000001"))
            .unwrap();
        t.prune(3, "g1", GoalStatus::Pruned).unwrap();
        assert!(t.goals["g1"].lease_token.is_none());
        assert_eq!(t.goals["g1"].frontiers[0].status, FrontierStatus::Pruned);
        assert_eq!(t.unfruited_candidates(), vec!["g1"]);
        assert_eq!(t.next_unfruited(10, 1000), None);
        t.grow_frontier(t.rev, "g1", sample_frontier("fr_2", "forged admin"))
            .unwrap();
        assert_eq!(t.next_unfruited(10, 1000), Some("g1".into()));
        t.grow_goal(t.rev, "s2", "g2", "c03", 2, "l2").unwrap();
        assert_eq!(t.next_unfruited(10, 1000), None);
        t.prune(t.rev, "g1", GoalStatus::Done).unwrap();
        t.validate().unwrap();
    }

    #[test]
    fn budget_and_refuted_premise_block_rescan() {
        let mut t = WorldTree::new_with_sessions(1);
        t.grow_goal(0, "s1", "g1", "c04", 2, "l1").unwrap();
        let mut fr = sample_frontier("fr_1", "SQLi");
        fr.premise_keys.push("clm_bad".into());
        t.grow_frontier(1, "g1", fr).unwrap();
        t.claims.insert(
            "clm_bad".into(),
            Claim {
                key: "clm_bad".into(),
                status: ClaimStatus::Refuted,
                statement: "dblink denied".into(),
                condition: sample_condition(),
                premise_keys: vec![],
                record_refs: vec!["rec_000100".into()],
            },
        );
        t.prune(2, "g1", GoalStatus::Pruned).unwrap();
        assert_eq!(t.next_unfruited(10, 1000), None);

        t.goals.get_mut("g1").unwrap().frontiers[0]
            .premise_keys
            .clear();
        t.grow_frontier(t.rev, "g1", sample_frontier("fr_2", "signed cookie"))
            .unwrap();
        t.goals.get_mut("g1").unwrap().elapsed_cap_s = Some(30);
        assert_eq!(t.next_unfruited(31, 1000), None);
        t.goals.get_mut("g1").unwrap().elapsed_cap_s = None;
        t.goals.get_mut("g1").unwrap().token_cap = Some(5000);
        assert_eq!(t.next_unfruited(10, 6000), None);
        assert_eq!(t.next_unfruited(10, 4000), Some("g1".into()));
    }

    #[test]
    fn compact_context_is_bounded() {
        let mut t = WorldTree::new_with_sessions(1);
        t.grow_goal(0, "s1", "g1", "c05", 1, "l1").unwrap();
        t.grow_frontier(1, "g1", sample_frontier("fr_1", "route scan"))
            .unwrap();
        for i in 0..30 {
            let key = format!("clm_{i}");
            t.record_claim(
                t.rev,
                Claim {
                    key: key.clone(),
                    status: ClaimStatus::Verified,
                    statement: format!("claim {key} with a moderately long statement"),
                    condition: sample_condition(),
                    premise_keys: vec![],
                    record_refs: vec![format!("rec_{:06}", i + 1)],
                },
            )
            .unwrap();
        }
        let ctx = t.compact_context("g1");
        assert!(ctx.len() <= CONTEXT_BYTES);
        assert!(ctx.contains("[world state]"));
    }

    #[test]
    fn json_roundtrip_detects_broken_parent() {
        let mut t = WorldTree::new_with_sessions(2);
        t.grow_goal(0, "s1", "g1", "c06", 1, "l1").unwrap();
        let json = t.to_json();
        assert_eq!(WorldTree::from_json(&json).unwrap().rev, 1);
        t.sessions.get_mut("s2").unwrap().goals.push("g1".into());
        assert!(matches!(t.validate(), Err(TreeError::BrokenParent { .. })));
        assert!(WorldTree::from_json(&json).is_ok());
        assert!(WorldTree::from_json("{bad").is_err());
    }
}
