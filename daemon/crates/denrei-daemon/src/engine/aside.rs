//! A background subagent's work beside the turn, in a Claude Code conversation the daemon runs
//! (docs/spec/03-session-lifecycle.md#a-background-subagents-work): it goes on when the turn
//! ends or is stopped, and what it does starts no turn. What it asks for while none runs is
//! shown as a turn awaiting approval, which is over once that is answered.

use super::*;

impl Engine {
    /// Whether hook `input` of session `sid` is a background subagent's of a process the daemon
    /// runs.
    pub(super) fn of_background_agent(&self, sid: &str, input: &Value) -> bool {
        let Some(agent) = s_str(input, "agent_id") else {
            return false;
        };
        self.is_owned(sid)
            && self.sessions.get(sid).is_some_and(|s| {
                s.rec.agent == Agent::Claude
                    // The summary's list is cut short; the driver's isn't.
                    && (s.background
                        .iter()
                        .any(|t| t.kind == "subagent" && t.id == agent)
                        || self.tasks.get(sid).is_some_and(|t| t.runs_agent(agent)))
            })
    }

    /// No turn runs in session `sid`, and a background subagent waits for an approval: shown as
    /// a turn that awaits it. The process still waits for the next instruction, which waits for
    /// the answer.
    pub(super) fn aside_turn(&mut self, sid: &str) {
        let Some(s) = self.sessions.get(sid) else {
            return;
        };
        let origin = s.rec.turn_origin.unwrap_or(Origin::Device);
        self.set_turn(sid, TurnState::AwaitingApproval, Some(origin));
        if let Some(s) = self.sessions.get_mut(sid) {
            s.rec.aside = true;
            s.own_turn = true;
        }
        self.carry_aside(sid);
    }

    /// What the background subagents of session `sid` ask for goes over to the turn shown from
    /// now on: one that was held behind another is shown when its time comes.
    pub(super) fn carry_aside(&mut self, sid: &str) {
        let Some(s) = self.sessions.get_mut(sid) else {
            return;
        };
        let gen_ = s.rec.turn_gen;
        for a in s.approvals.iter_mut().filter(|a| a.aside) {
            a.turn_gen = gen_;
        }
        if !s.approvals.is_empty() {
            self.show_next_approval(sid);
            self.refresh_turn(sid);
        }
    }

    /// Nothing asked beside a turn is left: no turn runs, and what is queued goes on.
    pub(super) fn aside_over(&mut self, sid: &str) {
        self.set_turn(sid, TurnState::Idle, None);
        // One that was to go once no turn runs goes now.
        if !self.owned_turn_over(sid, None)
            && let Some(s) = self.sessions.get(sid)
            && !s.queue.is_empty()
            && let Some(w) = &s.waiter
        {
            let _ = w.tx.send(WaitSignal::Wake);
        }
    }

    /// The turn of session `sid` is over: its approvals expire. What a background subagent
    /// asks for still waits, and is returned as what is left.
    pub(super) fn close_turns_approvals(&mut self, sid: &str) -> bool {
        let Some(s) = self.sessions.get_mut(sid) else {
            return false;
        };
        let (kept, its): (Vec<Approval>, Vec<Approval>) = std::mem::take(&mut s.approvals)
            .into_iter()
            .partition(|a| a.aside);
        s.approvals = its;
        self.close_approvals(sid);
        let left = !kept.is_empty();
        if let Some(s) = self.sessions.get_mut(sid) {
            s.approvals = kept;
        }
        left
    }

    /// Run `run` of owned Claude Code session `sid` began a turn no instruction started: its
    /// own, for what ended in the background, say. What is sent meanwhile waits for its end.
    pub(super) fn own_turn(&mut self, sid: &str, run: u64) {
        let current = self
            .owned_launch(sid)
            .is_some_and(|l| l.run == run && l.held == owned::Held::Daemon);
        let idle = self
            .sessions
            .get(sid)
            .is_some_and(|s| s.rec.turn == TurnState::Idle || s.rec.aside);
        if current && idle && self.rc_is_on(sid) {
            self.release_waiter(sid);
            self.background_turn(sid);
            self.carry_aside(sid);
        }
    }
}
