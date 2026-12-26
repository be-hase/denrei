//! What a Codex thread the daemon runs reports, as devices see it. The driver isn't run: the
//! tests report what it would (`owned/codex/tests.rs` drives it against a fake app-server).

use super::launching::{CSID, Lab, codex_hook, codex_launch, lab_rollout};
use super::*;

/// A Codex session in the turn its launch's instruction started, and its rollout.
struct Thread {
    _lab: Lab,
    rollout: String,
    e: Engine,
}

impl Thread {
    fn new() -> Self {
        let lab = Lab::new();
        let rollout = lab_rollout(&lab);
        let mut e = lab.engine(Config::default());
        codex_launch(&lab, &mut e, &rollout, "go");
        Self {
            _lab: lab,
            rollout,
            e,
        }
    }

    fn hook(&mut self, event: &str, extra: Value) -> HookReply {
        codex_hook(&mut self.e, &self.rollout, event, extra)
    }

    fn turn(&self) -> TurnState {
        self.e.session(CSID).unwrap().turn
    }

    /// A request to run `command`, shown on devices.
    fn asks(&mut self, tool: &str, command: &str) -> PermWait {
        let tool_input = json!({"command": command});
        self.hook(
            "PreToolUse",
            json!({"tool_name": tool, "tool_input": tool_input, "tool_use_id": "i1"}),
        );
        match self.hook(
            "PermissionRequest",
            json!({"tool_name": tool, "tool_input": tool_input, "tool_use_id": "i1", "cwd": "/w"}),
        ) {
            HookReply::PermWait(p) => p,
            _ => panic!("expected an approval wait"),
        }
    }

    fn decide(&mut self, decision: Decision) -> CommandResult {
        let n = self.e.sessions[CSID].rec.approval_seq;
        let decide = CommandOp::ApprovalDecide {
            s: CSID.into(),
            n,
            decision,
            reason: None,
            digest: None,
        };
        command(&mut self.e, "dev", &cmd(decide))
    }

    fn command(&mut self, op: CommandOp) {
        let r = self.e.command("dev", &cmd(op));
        assert!(r.ok, "{r:?}");
    }
}

fn resolved(evs: &[EventBody]) -> Vec<ApprovalResolution> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::ApprovalResolved { decision, .. } => Some(*decision),
            _ => None,
        })
        .collect()
}

#[test]
fn a_codex_turn_shows_its_calls_and_requests() {
    let mut t = Thread::new();
    let mut events = t.e.subscribe();
    // The patch is the diff, and the text result carries the exit code.
    let patch = "*** Begin Patch\n*** Add File: hello.txt\n+hello\n*** End Patch\n";
    let call = json!({"tool_name": "apply_patch", "tool_input": {"command": patch},
        "tool_use_id": "p1"});
    assert_eq!(done(t.hook("PreToolUse", call.clone())), None);
    let mut end = call;
    end["tool_response"] = json!("Exit code: 0\nOutput:\nSuccess. Updated:\nA hello.txt\n");
    assert_eq!(done(t.hook("PostToolUse", end)), None);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ToolStarted { name, diff: Some(d), .. }
            if name == "apply_patch" && d.contains("*** Add File: hello.txt"))));
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::ToolFinished { ok: true, excerpt: Some(x), .. } if x.contains("A hello.txt"))));

    // A request shows where it runs, and can't be allowed for the session.
    let mut p = t.asks("Bash", "curl -sI https://example.com");
    assert_eq!(t.turn(), TurnState::AwaitingApproval);
    assert!(drain(&mut events).iter().any(|b| matches!(b,
        EventBody::ApprovalRequested { n: 1, options, command: Some(c), cwd: Some(d), .. }
            if *options == vec![Decision::Allow, Decision::Deny]
                && c == "curl -sI https://example.com"
                && d == "/w")));
    // Codex has no session-wide rule to add: allowed once, and reported as such.
    let r = t.decide(Decision::AllowSession);
    assert!(r.ok, "{r:?}");
    assert!(r.message.as_deref().unwrap().contains("allowed once"));
    assert!(matches!(
        p.rx.try_recv(),
        Ok(PermOutcome::Allow {
            updated_permissions: None
        })
    ));
    // The allow counts once the driver, right before it answers Codex, has asked for it.
    assert!(resolved(&drain(&mut events)).is_empty());
    assert_eq!(t.e.owned_finish_allow(CSID, p.key), AllowCheck::Allow);
    assert_eq!(resolved(&drain(&mut events)), [ApprovalResolution::Allow]);
    assert_eq!(t.turn(), TurnState::Running);

    let end = t.hook("Stop", json!({"last_assistant_message": "done"}));
    assert!(matches!(end, HookReply::StopWait(_)));
    assert!(drain(&mut events).iter().any(|b| matches!(b,
        EventBody::MessageAssistant { is_final: true, markdown, .. } if markdown == "done")));
    assert_eq!(t.turn(), TurnState::Idle);
}

#[test]
fn an_allow_checked_while_the_session_moved_on_doesnt_go_through() {
    let stop = || CommandOp::TurnStop {
        s: CSID.into(),
        generation: None,
    };
    for meanwhile in [
        "the turn is stopped",
        "the turn ended",
        "a new turn",
        "a new turn, then stopped",
        "the session is being ended",
    ] {
        let mut t = Thread::new();
        let p = t.asks("Bash", "make");
        assert!(t.decide(Decision::Allow).ok);
        let mut events = t.e.subscribe();
        let want = match meanwhile {
            "the turn is stopped" => {
                t.command(stop());
                AllowCheck::Deny(STOP_REASON.into())
            }
            "the session is being ended" => {
                t.command(CommandOp::SessionEnd {
                    s: Some(CSID.into()),
                    launch: None,
                });
                AllowCheck::Deny(STOP_REASON.into())
            }
            "the turn ended" => {
                let _ = t.hook("Stop", json!({"last_assistant_message": "done"}));
                AllowCheck::HandBack
            }
            _ => {
                let _ = t.hook("Stop", json!({"last_assistant_message": "done"}));
                t.hook("UserPromptSubmit", json!({"prompt": "something else"}));
                if meanwhile != "a new turn" {
                    // That turn's stop isn't this request's answer.
                    t.command(stop());
                }
                AllowCheck::HandBack
            }
        };
        assert_eq!(t.e.owned_finish_allow(CSID, p.key), want, "{meanwhile}");
        // Nothing is left pending in the store for a restart to load.
        assert!(
            t.e.store.pending_approvals().unwrap().is_empty(),
            "{meanwhile}"
        );
        let resolved = resolved(&drain(&mut events));
        assert_eq!(resolved.len(), 1, "{meanwhile}");
        assert_ne!(resolved[0], ApprovalResolution::Allow, "{meanwhile}");
        // Once only.
        assert_eq!(
            t.e.owned_finish_allow(CSID, p.key),
            AllowCheck::HandBack,
            "{meanwhile}"
        );
    }
}

#[test]
fn a_patch_that_masking_changes_is_partial() {
    let mut t = Thread::new();
    let mut events = t.e.subscribe();
    let _p = t.asks(
        "apply_patch",
        "*** Begin Patch\n*** Add File: a.env\n+TOKEN=ghp_0123456789abcdefghijklmnopqrstuvwxyzAB\n*** End Patch\n",
    );
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalRequested {
            diff_partial: true,
            ..
        }
    )));
}

/// Codex's patch is the agent's text: one that reads as the daemon's marker gets no code.
#[test]
fn a_patch_like_a_marker_has_no_detail() {
    let mut t = Thread::new();
    let mut events = t.e.subscribe();
    let patch = "/w/a.txt: (diff not available)";
    let _p = t.asks("apply_patch", patch);
    assert!(drain(&mut events).iter().any(|b| matches!(
        b,
        EventBody::ApprovalRequested {
            diff: Some(d),
            diff_detail: None,
            ..
        } if d == patch
    )));
}

/// A turn typed at the Mac is the PC's, but for a prompt with a marker an earlier version of
/// denrei left at Codex, which starts none.
#[test]
fn a_prompt_typed_at_the_mac_starts_a_turn_of_the_pc() {
    let mut t = Thread::new();
    let _ = t.hook("Stop", json!({"last_assistant_message": "done"}));
    let mut events = t.e.subscribe();
    t.hook(
        "UserPromptSubmit",
        json!({"prompt": "[denrei abcdefgh] go"}),
    );
    assert_eq!(t.turn(), TurnState::Idle);
    assert!(drain(&mut events).is_empty());
    t.hook("UserPromptSubmit", json!({"prompt": "and the tests"}));
    assert_eq!(t.turn(), TurnState::Running);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|b| matches!(
        b,
        EventBody::TurnUpdated {
            origin: Origin::Pc,
            state: TurnState::Running,
            ..
        }
    )));
    assert!(evs.iter().any(|b| matches!(b,
        EventBody::MessageUser { origin: Origin::Pc, text, .. } if text == "and the tests")));
}

#[test]
fn the_rollout_is_read_between_hooks() {
    use super::tail::{follow, texts};
    use std::io::Write;
    let mut t = Thread::new();
    // The cursor goes to the rollout's end as its driver opens the thread.
    let end = std::fs::metadata(&t.rollout).unwrap().len();
    let rec = &mut t.e.sessions.get_mut(CSID).unwrap().rec;
    rec.transcript_offset = end;
    let mut events = t.e.subscribe();
    let now = Instant::now();
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&t.rollout)
        .unwrap();
    let said = |t: &str| json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": t}]}});
    // Reasoning isn't mirrored; text the turn goes on from is, before the next report.
    for line in [
        json!({"type": "response_item", "payload": {"type": "reasoning", "summary": [{"type": "summary_text", "text": "thinking about it"}], "content": [{"type": "reasoning_text", "text": "secret thoughts"}]}}),
        said("Checking the files first."),
        json!({"type": "event_msg", "payload": {"type": "agent_message", "message": "Checking the files first."}}),
        json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": "{}", "call_id": "c1"}}),
    ] {
        writeln!(f, "{line}").unwrap();
    }
    follow(&mut t.e, now);
    assert_eq!(
        texts(&drain(&mut events)),
        vec![(false, "Checking the files first.".to_owned())]
    );
    // The reply the rollout ends with waits for Stop, followed by Codex's own records.
    writeln!(f, "{}", said("done")).unwrap();
    writeln!(
        f,
        "{}",
        json!({"type": "event_msg", "payload": {"type": "token_count"}})
    )
    .unwrap();
    follow(&mut t.e, now);
    follow(&mut t.e, now + Duration::from_secs(2));
    assert!(texts(&drain(&mut events)).is_empty());
    let _w = t.hook("Stop", json!({"last_assistant_message": "done"}));
    assert_eq!(texts(&drain(&mut events)), vec![(true, "done".to_owned())]);
    assert!(t.e.tails_wanted().is_empty());
}
