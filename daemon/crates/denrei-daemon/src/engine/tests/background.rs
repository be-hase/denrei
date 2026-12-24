//! Background tasks and subagents: what a session shows as running. What one asks for between
//! turns, and the turns Claude Code goes on with by itself, are tested with the agent's fake
//! (`owned/tests/tasks.rs`).

use super::*;

fn running(id: &str, kind: &str, description: &str) -> Value {
    let mut t = json!({"id": id, "type": kind, "status": "running", "description": description});
    if kind == "subagent" {
        t["agent_type"] = json!("Explore");
    }
    t
}

#[test]
fn a_background_subagent_shows_until_it_ends() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "look around in the background");
    done(hook(
        &mut e,
        "SubagentStart",
        json!({"agent_id": "a1", "agent_type": "Explore"}),
    ));
    let s = e.session(SID).unwrap();
    assert_eq!(s.subagents.len(), 1);
    assert_eq!(s.subagents[0].id, "a1");
    assert_eq!(s.subagents[0].agent_type.as_deref(), Some("Explore"));
    assert_eq!(s.turn, TurnState::Running);

    // The turn ends with the subagent still running: the process waits all the same.
    let reply = hook(
        &mut e,
        "Stop",
        json!({
            "last_assistant_message": "It runs in the background.",
            "background_tasks": [running("a1", "subagent", "Look around"),
                running("b1", "shell", "npm run dev"),
                {"id": "b0", "type": "shell", "status": "completed"}],
        }),
    );
    assert!(matches!(reply, HookReply::StopWait(_)));
    let s = e.session(SID).unwrap();
    assert_eq!(s.turn, TurnState::Idle);
    assert_eq!(s.background.len(), 2, "only what runs");
    assert_eq!(s.background[0].kind, "subagent");
    assert_eq!(s.background[0].description, "Look around");
    assert_eq!(s.background[1].kind, "shell");
    assert_eq!(s.background[1].agent_type, None);
    assert_eq!(s.subagents.len(), 1, "a background subagent runs on");

    done(hook(&mut e, "SubagentStop", json!({"agent_id": "a1"})));
    let s = e.session(SID).unwrap();
    assert!(s.subagents.is_empty());
    assert_eq!(s.background.len(), 1);
}

#[test]
fn nothing_runs_in_the_summary_without_remote_control() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "ask a subagent");
    done(hook(&mut e, "SubagentStart", json!({"agent_id": "a1"})));
    assert_eq!(e.session(SID).unwrap().subagents.len(), 1);
    e.command("dev", &cmd(CommandOp::SessionRcOff { s: SID.into() }));
    assert!(e.session(SID).unwrap().subagents.is_empty());
    done(hook(&mut e, "SubagentStart", json!({"agent_id": "a2"})));
    assert!(e.session(SID).unwrap().subagents.is_empty());
}

#[test]
fn the_lists_are_capped_and_clipped() {
    let mut e = engine();
    let mut w = launched(&mut e);
    deliver(&mut e, &mut w, "fan out");
    for n in 0..(MAX_RUNNING + 4) {
        done(hook(
            &mut e,
            "SubagentStart",
            json!({"agent_id": format!("a{n}"), "agent_type": "Explore"}),
        ));
    }
    // A repeated start adds nothing.
    done(hook(&mut e, "SubagentStart", json!({"agent_id": "a0"})));
    assert_eq!(e.session(SID).unwrap().subagents.len(), MAX_RUNNING);
    let mut tasks: Vec<Value> = (0..(MAX_RUNNING + 4))
        .map(|n| running(&format!("b{n}"), "shell", &"x".repeat(MAX_RUNNING_TEXT * 2)))
        .collect();
    hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": tasks}),
    );
    let s = e.session(SID).unwrap();
    assert_eq!(s.background.len(), MAX_RUNNING);
    assert!(s.background[0].description.chars().count() <= MAX_RUNNING_TEXT + 1);
    assert!(
        s.subagents.is_empty(),
        "ended with the turn: none is in the background"
    );
    // A subagent is never the one left out.
    tasks.push(running("a1", "subagent", "Look around"));
    hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": tasks}),
    );
    let s = e.session(SID).unwrap();
    assert_eq!(s.background.len(), MAX_RUNNING);
    assert_eq!(s.background[0].id, "a1");
}
