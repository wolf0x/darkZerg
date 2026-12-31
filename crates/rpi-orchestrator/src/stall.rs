//! Stall detection (SDD §4.3 enhanced guard).
//!
//! `dispatch` already reports "no progress" when nothing is *ready* while
//! pending nodes remain. That misses the other spin mode: waves keep running
//! (children exit, some fail, the graph is edited back and forth) yet no node
//! ever reaches `done`. After `RPI_ORCHESTRATOR_STALL_WAVES` consecutive waves
//! with zero newly-done nodes, dispatch pauses and injects a notice; the model
//! must either change the plan or explicitly acknowledge with
//! `dispatch(acknowledgeStall=true)`.

/// Env var: number of consecutive no-new-done waves before pausing. `0` disables.
pub const STALL_ENV: &str = "RPI_ORCHESTRATOR_STALL_WAVES";
pub const DEFAULT_STALL_WAVES: u32 = 3;
pub const MAX_STALL_WAVES: u32 = 100;

/// Read the configured threshold. Invalid values fall back to the default;
/// `0` disables the guard.
pub(crate) fn configured_limit() -> u32 {
    match std::env::var(STALL_ENV) {
        Ok(raw) => raw
            .trim()
            .parse::<u32>()
            .map(|value| value.min(MAX_STALL_WAVES))
            .unwrap_or(DEFAULT_STALL_WAVES),
        Err(_) => DEFAULT_STALL_WAVES,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StallState {
    /// Consecutive completed waves that produced no newly-done node.
    pub streak: u32,
    /// True once the threshold was reached; dispatch refuses until cleared.
    pub stalled: bool,
}

impl StallState {
    pub(crate) fn reset(&mut self) {
        self.streak = 0;
        self.stalled = false;
    }

    /// Record one completed wave. `new_done` is how many nodes became `done`
    /// during it. Returns `true` when this wave *newly* trips the guard.
    pub(crate) fn record_wave(&mut self, new_done: usize, limit: u32) -> bool {
        if limit == 0 {
            self.reset();
            return false;
        }
        if new_done > 0 {
            self.streak = 0;
            return false;
        }
        self.streak = self.streak.saturating_add(1);
        if self.streak >= limit && !self.stalled {
            self.stalled = true;
            return true;
        }
        false
    }

    /// Clear a stall after the caller explicitly acknowledged it.
    pub(crate) fn acknowledge(&mut self) {
        self.reset();
    }

    pub(crate) fn notice(&self, limit: u32) -> String {
        format!(
            "STALLED: {} consecutive wave(s) produced no new done nodes (limit {limit}). \
             Dispatch is paused. Revise the graph (plan update) and then call dispatch with \
             acknowledgeStall=true, or replace the plan with plan(action=set).",
            self.streak
        )
    }

    pub(crate) fn to_details(&self, limit: u32) -> serde_json::Value {
        serde_json::json!({"streak": self.streak, "stalled": self.stalled, "limit": limit})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trips_after_n_waves_without_new_done() {
        let mut state = StallState::default();
        assert!(!state.record_wave(0, 3));
        assert!(!state.record_wave(0, 3));
        assert!(state.record_wave(0, 3));
        assert!(state.stalled);
        assert_eq!(state.streak, 3);
        assert!(state.notice(3).contains("STALLED"));
    }

    #[test]
    fn a_wave_with_new_done_resets_the_streak() {
        let mut state = StallState::default();
        state.record_wave(0, 2);
        assert_eq!(state.streak, 1);
        assert!(!state.record_wave(1, 2));
        assert_eq!(state.streak, 0);
        assert!(!state.stalled);
    }

    #[test]
    fn zero_disables_and_acknowledge_clears() {
        let mut state = StallState::default();
        assert!(!state.record_wave(0, 0));
        assert!(!state.stalled);
        state.record_wave(0, 1);
        assert!(state.stalled);
        state.acknowledge();
        assert!(!state.stalled);
        assert_eq!(state.streak, 0);
    }
}
