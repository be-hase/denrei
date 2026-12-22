//! Background tasks and subagents: what a session shows as running, and a Stop that leaves
//! a background subagent running.

use super::*;

fn running(id: &str, kind: &str, description: &str) -> Value {
    let mut t = json!({"id": id, "type": kind, "status": "running", "description": description});
    if kind == "subagent" {
        t["agent_type"] = json!("Explore");
    }
    t
}

fn task_notification(id: &str, summary: &str) -> String {
    format!(
        "<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n\
         <output-file>/tmp/tasks/{id}.output</output-file>\n<status>completed</status>\n\
         <summary>{summary}</summary>\n</task-notification>"
    )
}

fn turn_origins(evs: &[EventBody]) -> Vec<(TurnState, Origin)> {
    evs.iter()
        .filter_map(|b| match b {
            EventBody::TurnUpdated { state, origin, .. } => Some((*state, *origin)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_background_subagent_lets_the_stop_return_and_its_result_starts_a_turn() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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

    // The turn ends with the subagent still running: the hook doesn't wait.
    let reply = hook(
        &mut e,
        "Stop",
        json!({
            "last_assistant_message": "It runs in the background.",
            "background_tasks": [running("a1", "subagent", "Look around"), {"id": "b0", "type": "shell", "status": "completed"}],
        }),
    );
    assert_eq!(done(reply), None);
    let s = e.session(SID).unwrap();
    assert_eq!(s.turn, TurnState::Idle);
    assert_eq!(s.background.len(), 1, "only what runs");
    assert_eq!(s.background[0].kind, "subagent");
    assert_eq!(s.background[0].description, "Look around");
    assert_eq!(s.subagents.len(), 1, "a background subagent runs on");

    // Claude Code isn't waiting for input: the agent goes on when the subagent finishes.
    let mut events = e.subscribe();
    done(hook(
        &mut e,
        "Notification",
        json!({"notification_type": "idle_prompt", "message": "Claude is waiting for your input"}),
    ));
    assert!(drain(&mut events).is_empty());

    // What a device sends meanwhile waits for the next Stop.
    assert!(send(&mut e, "then summarize it").ok);
    assert_eq!(e.session(SID).unwrap().queue, 1);
    drain(&mut events);
    done(hook(
        &mut e,
        "SubagentStop",
        json!({"agent_id": "a1", "agent_type": "Explore", "last_assistant_message": "found it"}),
    ));
    let s = e.session(SID).unwrap();
    assert!(s.subagents.is_empty());
    assert!(s.background.is_empty());

    // Its result comes as a prompt of its own: a turn of the device's, as the one that left
    // the subagent running.
    let prompt = task_notification("a1", "Agent \"Look around\" completed");
    assert_eq!(
        done(hook(
            &mut e,
            "UserPromptSubmit",
            json!({"prompt_id": "p2", "prompt": prompt}),
        )),
        None
    );
    assert_eq!(turn(&e), TurnState::Running);
    let evs = drain(&mut events);
    assert_eq!(
        turn_origins(&evs),
        vec![(TurnState::Running, Origin::Device)]
    );
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::Notice { code, text, detail, .. }
            if code == "background.done"
                && text == "A background task finished: Agent \"Look around\" completed"
                && detail.as_ref().unwrap()["code"] == "background_done")),
        "{evs:?}"
    );
    assert!(
        !evs.iter()
            .any(|b| matches!(b, EventBody::MessageUser { .. })),
        "not shown as typed at the PC"
    );

    // Its Stop takes what was sent.
    match hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "The subagent found it."}),
    ) {
        HookReply::Deliver(_) => {}
        _ => panic!("expected a delivery"),
    }
}

#[test]
fn a_background_shell_keeps_the_stop_waiting() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "start the server");
    match hook(
        &mut e,
        "Stop",
        json!({
            "last_assistant_message": "The server runs.",
            "background_tasks": [running("b1", "shell", "npm run dev")],
        }),
    ) {
        HookReply::StopWait(_) => {}
        _ => panic!("expected a wait"),
    }
    let s = e.session(SID).unwrap();
    assert_eq!(s.background.len(), 1);
    assert_eq!(s.background[0].kind, "shell");
    assert_eq!(s.background[0].agent_type, None);
}

#[test]
fn a_task_notification_while_the_stop_waits_starts_no_turn() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    let prompt = task_notification("b1", "Background command completed");
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt_id": "p2", "prompt": prompt}),
    ));
    assert_eq!(turn(&e), TurnState::Idle);
}

#[test]
fn nothing_runs_in_the_summary_without_remote_control() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "ask a subagent");
    done(hook(&mut e, "SubagentStart", json!({"agent_id": "a1"})));
    assert_eq!(e.session(SID).unwrap().subagents.len(), 1);
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "/denrei:off", "prompt_id": "p9"}),
    ));
    assert!(e.session(SID).unwrap().subagents.is_empty());
    done(hook(&mut e, "SubagentStart", json!({"agent_id": "a2"})));
    assert!(e.session(SID).unwrap().subagents.is_empty());
}

#[test]
fn the_lists_are_capped_and_clipped() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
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
    let tasks: Vec<Value> = (0..(MAX_RUNNING + 4))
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
}

#[test]
fn a_background_subagents_tool_call_between_turns_is_a_turn_of_the_same_origin() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "look around in the background");
    done(hook(
        &mut e,
        "SubagentStart",
        json!({"agent_id": "a1", "agent_type": "Explore"}),
    ));
    let reply = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": [running("a1", "subagent", "Look around")]}),
    );
    assert_eq!(done(reply), None);
    assert!(send(&mut e, "then summarize it").ok);
    let mut events = e.subscribe();
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"agent_id": "a1", "agent_type": "Explore", "tool_name": "Bash",
               "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ));
    let evs = drain(&mut events);
    assert_eq!(
        turn_origins(&evs),
        vec![(TurnState::Running, Origin::Device)]
    );
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::ToolStarted { .. }))
    );
    // The result goes on in that turn, and its Stop takes what was sent.
    let prompt = task_notification("a1", "Agent \"Look around\" completed");
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt_id": "p2", "prompt": prompt}),
    ));
    assert!(
        turn_origins(&drain(&mut events)).is_empty(),
        "no other turn"
    );
    match hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "found it"}),
    ) {
        HookReply::Deliver(_) => {}
        _ => panic!("expected a delivery"),
    }
}

#[test]
fn a_subagent_beyond_the_cap_still_ends_the_wait() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "fan out");
    let mut tasks: Vec<Value> = (0..MAX_RUNNING + 2)
        .map(|n| running(&format!("b{n}"), "shell", "npm run dev"))
        .collect();
    tasks.push(running("a1", "subagent", "Look around"));
    let reply = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": tasks}),
    );
    assert_eq!(done(reply), None);
    let s = e.session(SID).unwrap();
    assert_eq!(s.background.len(), MAX_RUNNING);
    assert_eq!(s.background[0].id, "a1");
}

#[test]
fn a_session_that_ends_lists_nothing() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "look around in the background");
    done(hook(&mut e, "SubagentStart", json!({"agent_id": "a1"})));
    hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": [running("a1", "subagent", "Look around")]}),
    );
    done(hook(&mut e, "SessionEnd", json!({"reason": "other"})));
    let s = e.session(SID).unwrap();
    assert!(s.background.is_empty() && s.subagents.is_empty());
}

#[test]
fn a_background_subagents_request_that_came_in_as_the_turn_began_is_of_it() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "fan out in the background");
    let reply = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": [
            running("a1", "subagent", "One"), running("a2", "subagent", "Two")]}),
    );
    assert_eq!(done(reply), None);
    // a2's request arrives between turns, and its reads take a while.
    let request = input(
        json!({"hook_event_name": "PermissionRequest", "agent_id": "a2",
        "tool_name": "Bash", "tool_input": {"command": "make"}}),
    );
    let turn_gen = e.hook_turn_gen(Agent::Claude, &request);
    // Meanwhile a1's tool call starts the background turn.
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"agent_id": "a1", "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ));
    assert_eq!(turn(&e), TurnState::Running);
    let r = e.hook(HookCall {
        agent: Agent::Claude,
        event: "PermissionRequest".into(),
        input: request,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        turn_gen,
        base: None,
        arrival: None,
        owned: false,
    });
    assert!(matches!(r, HookReply::PermWait(_)), "shown on devices");
    assert_eq!(turn(&e), TurnState::AwaitingApproval);
}

#[test]
fn in_a_pc_background_turn_hooks_after_a_result_are_current() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "fan out", "prompt_id": "p1"}),
    ));
    let reply = hook(
        &mut e,
        "Stop",
        json!({"prompt_id": "p1", "last_assistant_message": "ok", "background_tasks": [
            running("a1", "subagent", "One"), running("a2", "subagent", "Two")]}),
    );
    assert_eq!(done(reply), None);
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"prompt_id": "p1", "agent_id": "a1", "tool_name": "Bash",
               "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ));
    assert_eq!(turn(&e), TurnState::Running);
    // a1's result: the agent goes on in this turn, and its hooks name the new prompt.
    let prompt = task_notification("a1", "Agent \"One\" completed");
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt_id": "p2", "prompt": prompt}),
    ));
    let mut events = e.subscribe();
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"prompt_id": "p2", "agent_id": "a2", "tool_name": "Bash",
               "tool_input": {"command": "pwd"}, "tool_use_id": "t2"}),
    ));
    let evs = drain(&mut events);
    assert!(
        evs.iter()
            .any(|b| matches!(b, EventBody::ToolStarted { .. })),
        "{evs:?}"
    );
}

/// A hook as the control socket gets it: its arrival and generation taken now, handled later
/// with `handle`.
fn arrive(e: &Engine, event: &str, extra: Value) -> HookCall {
    let mut extra = extra;
    extra["hook_event_name"] = json!(event);
    let input = input(extra);
    HookCall {
        agent: Agent::Claude,
        event: event.into(),
        turn_gen: e.hook_turn_gen(Agent::Claude, &input),
        input,
        diff: None,
        diff_token: None,
        sandbox: None,
        transcript: None,
        base: None,
        arrival: Some(next_arrival()),
        owned: false,
    }
}

fn stop_request(e: &mut Engine) {
    let stop = CommandOp::TurnStop {
        s: SID.into(),
        generation: None,
    };
    assert!(e.command("dev", &cmd(stop)).ok);
}

#[test]
fn a_request_that_came_in_before_the_turn_ended_isnt_the_next_background_turns() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "fan out in the background");
    let late = arrive(
        &e,
        "PermissionRequest",
        json!({"agent_id": "a1", "tool_name": "Bash", "tool_input": {"command": "make"}}),
    );
    let reply = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": [
            running("a1", "subagent", "One"), running("a2", "subagent", "Two")]}),
    );
    assert_eq!(done(reply), None);
    done(hook(
        &mut e,
        "PreToolUse",
        json!({"agent_id": "a2", "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_use_id": "t1"}),
    ));
    assert_eq!(done(e.hook(late)), None, "left to the PC");
    assert_eq!(turn(&e), TurnState::Running);
}

#[test]
fn a_request_that_came_in_before_a_result_is_still_current() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "go", "prompt_id": "p1"}),
    ));
    let request = arrive(
        &e,
        "PermissionRequest",
        json!({"prompt_id": "p1", "tool_name": "Bash", "tool_input": {"command": "make"}}),
    );
    let prompt = task_notification("a1", "Agent \"One\" completed");
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt_id": "p2", "prompt": prompt}),
    ));
    assert!(
        matches!(e.hook(request), HookReply::PermWait(_)),
        "shown on devices"
    );
}

#[test]
fn a_stop_ends_a_turn_a_result_came_in_while_it_stopped() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "go");
    stop_request(&mut e);
    assert_eq!(turn(&e), TurnState::Stopping);
    let prompt = task_notification("a1", "Agent \"One\" completed");
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt_id": "p2", "prompt": prompt}),
    ));
    let mut events = e.subscribe();
    let _ = hook(
        &mut e,
        "Stop",
        json!({"prompt_id": "p2", "last_assistant_message": "stopped"}),
    );
    assert_eq!(turn(&e), TurnState::Idle);
    assert!(
        drain(&mut events)
            .iter()
            .any(|b| matches!(b, EventBody::Notice { code, .. } if code == "turn.stopped"))
    );
}

#[test]
fn a_request_that_came_in_before_the_turn_ended_starts_no_background_turn() {
    let mut e = engine();
    let mut w = on_and_wait(&mut e);
    deliver(&mut e, &mut w, "look around in the background");
    let late = arrive(
        &e,
        "PermissionRequest",
        json!({"agent_id": "a1", "tool_name": "Bash", "tool_input": {"command": "make"}}),
    );
    let reply = hook(
        &mut e,
        "Stop",
        json!({"last_assistant_message": "ok", "background_tasks": [running("a1", "subagent", "One")]}),
    );
    assert_eq!(done(reply), None);
    assert_eq!(done(e.hook(late)), None, "left to the PC");
    assert_eq!(turn(&e), TurnState::Idle);
}

#[test]
fn a_request_stays_current_across_several_results() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "go", "prompt_id": "p1"}),
    ));
    let request = arrive(
        &e,
        "PermissionRequest",
        json!({"prompt_id": "p1", "tool_name": "Bash", "tool_input": {"command": "make"}}),
    );
    for (pid, task) in [("p2", "a1"), ("p3", "a2")] {
        let prompt = task_notification(task, "done");
        done(hook(
            &mut e,
            "UserPromptSubmit",
            json!({"prompt_id": pid, "prompt": prompt}),
        ));
    }
    assert!(
        matches!(e.hook(request), HookReply::PermWait(_)),
        "shown on devices"
    );
}

#[test]
fn a_stop_ends_a_pc_turn_a_result_came_in_while_it_stopped() {
    let mut e = engine();
    let _w = on_and_wait(&mut e);
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt": "go", "prompt_id": "p1"}),
    ));
    stop_request(&mut e);
    assert_eq!(turn(&e), TurnState::Stopping);
    let prompt = task_notification("a1", "Agent \"One\" completed");
    done(hook(
        &mut e,
        "UserPromptSubmit",
        json!({"prompt_id": "p2", "prompt": prompt}),
    ));
    let _ = hook(
        &mut e,
        "Stop",
        json!({"prompt_id": "p2", "last_assistant_message": "stopped"}),
    );
    assert_eq!(turn(&e), TurnState::Idle);
}
